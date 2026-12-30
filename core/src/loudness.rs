//! 音量平衡：依 EBU R128／BS.1770 量響度，決定每首歌的增益，並在背景慢慢分析整個音樂庫。
//!
//! 檔案裡已有 ReplayGain 或 R128 tag 就用它，沒有才解碼來量。音檔只讀不寫，結果都在資料庫的 `au_loud`。
use crate::db::{lock, Db};
use crate::leap::Leap;
use crate::library::{self as lib, Result};
use crate::player::{safe_open, seek_args, sought, Mpv};
use crate::tags;
use crate::wave::{self, Shape, Waves};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::time::timeout;

/// 目標響度，與 ReplayGain 2.0 相同，這樣有 tag 和沒有 tag 的歌才會一樣大聲。
pub const TARGET: f64 = -18.0;

// ---------- 量測 ----------

/// 每 0.1 LU 一格，從 -70 到 +30 LUFS。
const BINS: usize = 1000;
const FLOOR: f64 = -70.0;

/// 每 400 毫秒一塊的響度分布。存下來之後，專輯的響度不必重讀檔案就能算。
#[derive(Clone, Debug, PartialEq)]
pub struct Hist(Vec<u32>);

impl Default for Hist {
    fn default() -> Self {
        Self(vec![0; BINS])
    }
}

fn lufs(energy: f64) -> f64 {
    -0.691 + 10.0 * energy.log10()
}

fn energy(lufs: f64) -> f64 {
    10f64.powf((lufs + 0.691) / 10.0)
}

fn center(i: usize) -> f64 {
    FLOOR + (i as f64 + 0.5) / 10.0
}

impl Hist {
    fn add(&mut self, e: f64) {
        let i = (lufs(e) - FLOOR) * 10.0;
        if i >= 0.0 {
            self.0[(i as usize).min(BINS - 1)] += 1;
        }
    }

    fn join(&mut self, other: &Self) {
        self.0.iter_mut().zip(&other.0).for_each(|(a, b)| *a = a.saturating_add(*b));
    }

    /// 兩段式閘門：先去掉 -70 LUFS 以下，再去掉比平均低 10 LU 以上的。完全安靜或太短時沒有結果。
    pub fn loudness(&self) -> Option<f64> {
        let mean = |from: f64| {
            let (mut n, mut sum) = (0u64, 0.0);
            for (i, c) in self.0.iter().enumerate().filter(|(i, c)| **c > 0 && center(*i) >= from) {
                n += u64::from(*c);
                sum += f64::from(*c) * energy(center(i));
            }
            (n > 0).then(|| lufs(sum / n as f64))
        };
        mean(mean(FLOOR)? - 10.0)
    }

    /// 只存有內容的一段：起點，然後是每格的次數（七位一組）。
    fn pack(&self) -> Vec<u8> {
        let (Some(a), Some(b)) = (self.0.iter().position(|c| *c > 0), self.0.iter().rposition(|c| *c > 0)) else { return Vec::new() };
        let mut out = (a as u16).to_le_bytes().to_vec();
        for c in &self.0[a..=b] {
            let mut c = *c;
            while c > 127 {
                out.push(c as u8 | 128);
                c >>= 7;
            }
            out.push(c as u8);
        }
        out
    }

    fn unpack(b: &[u8]) -> Self {
        let mut h = Self::default();
        let Some((at, rest)) = b.split_first_chunk::<2>() else { return h };
        let (mut i, mut c, mut shift) = (usize::from(u16::from_le_bytes(*at)), 0u32, 0);
        for x in rest {
            c |= u32::from(x & 127).checked_shl(shift).unwrap_or(0);
            shift += 7;
            if x & 128 == 0 {
                if let Some(slot) = h.0.get_mut(i) {
                    *slot = c;
                }
                (i, c, shift) = (i + 1, 0, 0);
            }
        }
        h
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    /// BS.1770 的兩段濾波（頭部造成的高頻提升、低頻衰減），依取樣率重算係數。
    fn weighting(rate: f64) -> [Self; 2] {
        let (k, q) = ((PI * 1681.974450955533 / rate).tan(), 0.7071752369554196);
        let vh = 10f64.powf(3.999843853973347 / 20.0);
        let vb = vh.powf(0.4996667741545416);
        let a0 = 1.0 + k / q + k * k;
        let shelf = Self { b: [(vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0],
                           a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0] };
        let (k, q) = ((PI * 38.13547087602444 / rate).tan(), 0.5003270373238773);
        let a0 = 1.0 + k / q + k * k;
        [shelf, Self { b: [1.0, -2.0, 1.0], a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0] }]
    }

    /// 四階低通。標準定義在 48 kHz，高取樣率與 DSD 的超音波雜訊聽不到，不該算進響度。
    fn audible(rate: f64) -> [Self; 2] {
        let k = (PI * 22000.0 / rate).tan();
        [0.541196100146197, 1.3065629648763766].map(|q| {
            let a0 = 1.0 + k / q + k * k;
            Self { b: [k * k / a0, 2.0 * k * k / a0, k * k / a0], a: [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0] }
        })
    }

    fn run(&self, z: &mut [f64; 2], x: f64) -> f64 {
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// 取樣點之間的真實峰值：先升頻再看最大值。
struct Peak {
    phases: Vec<Vec<f32>>,
    /// 每個聲道前一批的最後幾個取樣
    past: Vec<Vec<f32>>,
    top: f64,
}

impl Peak {
    fn new(rate: u32, channels: usize) -> Self {
        const TAPS: usize = 49;
        let factor = if rate < 96000 { 4 } else if rate < 192_000 { 2 } else { 1 };
        let mut phases = vec![Vec::new(); factor];
        for i in 0..TAPS {
            let m = i as f64 - (TAPS - 1) as f64 / 2.0;
            let x = m * PI / factor as f64;
            let sinc = if m == 0.0 { 1.0 } else { x.sin() / x };
            phases[i % factor].push((sinc * 0.5 * (1.0 - (2.0 * PI * i as f64 / (TAPS - 1) as f64).cos())) as f32);
        }
        // 原本的取樣點直接比較，不必再濾一次
        phases.remove(0);
        let keep = TAPS.div_ceil(factor) - 1;
        Self { phases, past: vec![vec![0.0; keep]; channels], top: 0.0 }
    }

    fn feed(&mut self, channel: usize, x: &[f32]) {
        let mut top = x.iter().fold(0f32, |m, v| m.max(v.abs()));
        if !self.phases.is_empty() {
            let past = &mut self.past[channel];
            let keep = past.len();
            past.extend_from_slice(x);
            for h in &self.phases {
                top = top.max(loudest(past, h));
            }
            past.drain(..past.len() - keep);
        }
        self.top = self.top.max(f64::from(top));
    }
}

/// 濾過之後最大的絕對值。一次算十六個相鄰的，編譯器才能用向量指令；每一個照樣依序相加，結果一個位元都不差。
fn loudest(x: &[f32], h: &[f32]) -> f32 {
    const WIDE: usize = 16;
    let n = (x.len() + 1).saturating_sub(h.len());
    let (mut tops, mut at) = ([0f32; WIDE], 0);
    while at + WIDE <= n {
        let mut y = [0f32; WIDE];
        for (w, b) in x[at..at + h.len() - 1 + WIDE].windows(WIDE).rev().zip(h) {
            for (y, a) in y.iter_mut().zip(w) {
                *y += a * b;
            }
        }
        for (t, y) in tops.iter_mut().zip(y) {
            *t = if y.abs() > *t { y.abs() } else { *t };
        }
        at += WIDE;
    }
    let rest = x[at..].windows(h.len()).map(|w| w.iter().rev().zip(h).map(|(a, b)| a * b).sum::<f32>().abs());
    tops.into_iter().chain(rest).fold(0.0, f32::max)
}

/// 邊讀邊量，不必把整首放進記憶體。
pub struct Meter {
    channels: usize,
    weights: Vec<f64>,
    filters: Vec<Biquad>,
    state: Vec<Vec<[f64; 2]>>,
    /// 只要波形時不量
    peak: Option<Peak>,
    shape: Shape,
    /// 100 毫秒有多少取樣；四段合成一塊
    hop: usize,
    at: usize,
    sum: f64,
    last: [f64; 3],
    hops: usize,
    pub hist: Hist,
}

impl Meter {
    /// `mask` 是 WAVE 的聲道位置；沒有時當作一般的左右聲道。
    pub fn new(rate: u32, channels: usize, mask: u32) -> Self {
        let bits = (0..32).filter(|b| mask >> b & 1 == 1).collect::<Vec<_>>();
        let weights = (0..channels).map(|c| match bits.get(c) {
            Some(3) => 0.0,                      // 重低音不算
            Some(4 | 5 | 8..=10) => 1.41,        // 環繞
            _ => 1.0,
        }).collect();
        let r = f64::from(rate);
        let mut filters = Biquad::weighting(r).to_vec();
        if rate > 50000 {
            filters.extend(Biquad::audible(r));
        }
        Self { channels, weights, state: vec![vec![[0.0; 2]; filters.len()]; channels], filters, peak: Some(Peak::new(rate, channels)), shape: Shape::default(), hop: (rate as usize / 10).max(1),
               at: 0, sum: 0.0, last: [0.0; 3], hops: 0, hist: Hist::default() }
    }

    /// 交錯排列的取樣，長度必須是聲道數的倍數。
    pub fn feed(&mut self, x: &[f32]) {
        for c in 0..self.channels {
            let Some(peak) = &mut self.peak else { break };
            let one: Vec<f32> = x.iter().skip(c).step_by(self.channels).map(|v| if v.is_finite() { *v } else { 0.0 }).collect();
            peak.feed(c, &one);
        }
        for frame in x.chunks_exact(self.channels) {
            let mut now = 0.0;
            for (c, v) in frame.iter().enumerate() {
                let mut y = if v.is_finite() { f64::from(*v) } else { 0.0 };
                for (f, z) in self.filters.iter().zip(&mut self.state[c]) {
                    y = f.run(z, y);
                }
                now += self.weights[c] * y * y;
            }
            self.sum += now;
            self.shape.add(now);
            self.at += 1;
            if self.at == self.hop {
                let e = std::mem::take(&mut self.sum) / self.hop as f64;
                self.at = 0;
                self.hops += 1;
                if self.hops >= 4 {
                    self.hist.add((self.last.iter().sum::<f64>() + e) / 4.0);
                }
                self.last = [self.last[1], self.last[2], e];
            }
        }
        // 很小的殘值會讓運算慢上百倍
        self.state.iter_mut().flatten().flatten().filter(|z| z.abs() < 1e-30).for_each(|z| *z = 0.0);
    }

    pub fn peak(&self) -> f64 {
        self.peak.as_ref().map_or(0.0, |p| p.top)
    }
}

/// 量出來的結果。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measured {
    /// 太短或完全安靜時沒有
    pub lufs: Option<f64>,
    /// 真實峰值，1 是滿刻度
    pub peak: f64,
    pub hist: Hist,
    /// 進度條的波形，見 `wave.rs`
    pub wave: Vec<u8>,
}

#[derive(Debug, PartialEq)]
pub enum Stop {
    /// 讓路給別的工作，之後從頭再量這一首
    Yield,
    /// 解碼程式本身開不起來，不是檔案的問題
    Tool(String),
    Bad(String),
}

impl<E: std::fmt::Display> From<E> for Stop {
    fn from(e: E) -> Self {
        Stop::Bad(e.to_string())
    }
}

/// 現在可以用多快的速度讀硬碟。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pace {
    /// 不做了，這一首先放棄
    Quit,
    /// 先停一下
    Stop,
    /// 每秒最多讀幾個位元組
    Go(f64),
}

/// 暫停超過這段時間就放開檔案，不讓使用者改不了檔名。
const HOLD: Duration = Duration::from_secs(5);
/// 解碼的程式這麼久都沒有送出東西就當作卡住。
const STUCK: Duration = Duration::from_secs(60);

type Cut = Option<(f64, Option<f64>)>;

/// 峰值最多是滿刻度的幾倍（32 倍約 +30 dB）。再高就是檔案壞了，解出來的不是音樂，照它調等於沒有聲音。
/// 最吵的有損壓縮檔約 +11 dB。不看響度：滿刻度的測試音、噪音音樂本來就高於 0 LUFS。
macro_rules! most {
    () => { 32.0 };
}

/// 用 mpv 解碼一個檔案並量響度；和播放用同一套解碼，DSD 也是同樣轉法。
/// `cut`：只量檔案的這一段（秒）。
pub async fn measure(mpv: &Path, file: &Path, length: f64, cut: Cut, pace: &(dyn Fn() -> Pace + Sync)) -> std::result::Result<Measured, Stop> {
    let m = decode(mpv, file, length, cut, pace, true, 2.0).await?;
    if m.peak() > most!() {
        return Err(Stop::Bad("量到的峰值不合理".into()));
    }
    Ok(Measured { lufs: m.hist.loudness(), peak: m.peak(), wave: m.shape.bars(), hist: m.hist })
}

/// 只要波形。`rest`：算多久就休息幾倍。
pub(crate) async fn outline(mpv: &Path, file: &Path, length: f64, cut: Cut, pace: &(dyn Fn() -> Pace + Sync), rest: f64) -> std::result::Result<Vec<u8>, Stop> {
    Ok(decode(mpv, file, length, cut, pace, false, rest).await?.shape.bars())
}

/// `full`：連真實峰值也量。
async fn decode(mpv: &Path, file: &Path, length: f64, cut: Cut, pace: &(dyn Fn() -> Pace + Sync), full: bool, rest: f64) -> std::result::Result<Meter, Stop> {
    let song = crate::leap::from(file, tags::opened(file).map_err(|why| Stop::Bad(why.into()))?);
    // TAK 整軌的每一首不必都從頭讀；這樣解不開就照原來的方式
    if let Some(leap) = cut.and_then(|c| Leap::new(file, c.0)) {
        match decode_from(mpv, file, length, cut, pace, full, rest, leap.url(), true).await {
            Err(Stop::Bad(e)) => crate::log(&format!("從中間解碼失敗，改從頭讀：{e}")),
            r => return r,
        }
    }
    match decode_from(mpv, file, length, cut, pace, full, rest, &song, false).await {
        // 前面疊著標籤的，播放核心不一定認得出來
        Err(Stop::Bad(e)) => match tags::front(file).ok().filter(|n| *n > 0 && !song.starts_with("slice:")) {
            Some(n) => decode_from(mpv, file, length, cut, pace, full, rest, &crate::leap::from(file, n), false).await,
            None => Err(Stop::Bad(e)),
        },
        r => r,
    }
}

#[allow(clippy::too_many_arguments)]
async fn decode_from(mpv: &Path, file: &Path, length: f64, cut: Cut, pace: &(dyn Fn() -> Pace + Sync), full: bool, rest: f64, song: &str, stand: bool) -> std::result::Result<Meter, Stop> {
    let size = std::fs::metadata(file)?.len() as f64;
    let ext = tags::ext(&file.file_name().unwrap_or_default().to_string_lossy());
    // `gapless-audio=yes`：檔案中途換格式時（接起來的 MP3，或壞掉的地方剛好像另一種格式）照一開始的格式轉換。
    // 不加的話 mpv 會重開輸出，管道裡多出一個檔頭，被當成聲音；Windows 的管道不能再開一次，整首就失敗
    let mut args: Vec<String> = ["--no-config", "--no-video", "--no-terminal", "--load-scripts=no", "--ytdl=no", "--audio-display=no", "--cover-art-auto=no", "--sub-auto=no",
        "--ad-lavc-threads=1", "--audio-format=float", "--gapless-audio=yes", "--ao=pcm"].iter().map(|s| s.to_string()).chain(safe_open(&ext)).collect();
    if matches!(ext.as_str(), "dsf" | "dff" | "iso") {
        args.push(format!("--audio-samplerate={}", crate::player::DSD_RATE));
    }
    // 沒有索引的從中間開始時要先從頭讀過去，慢的網路上久一點才有聲音
    let first = if sought(&ext) && cut.is_some_and(|c| c.0 > 0.0) { STUCK * 2 } else { STUCK };
    args.extend((ext == "iso").then(|| crate::sacd::NO_CACHE.into()));
    let (mut size, mut length) = (size, length);
    if let Some((from, to)) = cut {
        args.push(format!("--start={from:.6}"));
        args.extend(seek_args(&ext, from));
        args.extend(to.map(|t| format!("--end={t:.6}")));
        let part = (to.unwrap_or(length) - from).max(0.0);
        if length > 0.0 {
            size *= (part / length).min(1.0);
        }
        length = part;
    }
    args.extend(stand.then(|| Leap::ARG.into()));
    let (mut child, mut src) = pipe(mpv, args, song.into(), first).await?;
    let mut head = Head::default();
    let (mut buf, mut pending) = (vec![0u8; 1 << 16], Vec::new());
    let mut meter: Option<Meter> = None;
    let (mut read, mut frames) = (0f64, 0f64);
    // 欠多少休息時間，以及上次結算的時刻
    let (mut debt, mut last) = (0f64, Instant::now());
    loop {
        let mut wait = Duration::ZERO;
        let limit = loop {
            match pace() {
                Pace::Go(x) => break x,
                Pace::Quit => return Err(Stop::Yield),
                Pace::Stop if wait >= HOLD => return Err(Stop::Yield),
                Pace::Stop => {
                    let t = Duration::from_millis(100);
                    tokio::time::sleep(t).await;
                    wait += t;
                }
            }
        };
        let n = match timeout(if meter.is_some() { STUCK } else { first }, src.read(&mut buf)).await.map_err(|_| "解碼沒有回應")? {
            // Windows 的管道在另一端結束時會回報中斷
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => 0,
            n => n?,
        };
        if n == 0 {
            break;
        }
        let before = read;
        let work = Instant::now();
        pending.extend_from_slice(&buf[..n]);
        if meter.is_none() && head.read(&mut pending)? {
            let mut m = Meter::new(head.rate, head.channels, head.mask);
            if !full {
                m.peak = None;
            }
            meter = Some(m);
        }
        if let Some(m) = &mut meter {
            let step = head.channels * 4;
            let whole = pending.len() / step * step;
            let x: Vec<f32> = pending[..whole].as_chunks().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            m.feed(&x);
            pending.drain(..whole);
            frames += (whole / step) as f64;
            // 讀了檔案的多少，由已經解碼的長度推算；長度不明時當作沒有壓縮
            read = if length > 0.0 { size * (frames / f64::from(head.rate) / length).min(1.0) } else { (frames * step as f64).min(size) };
        }
        // 算多久就休息多久，再加上硬碟的速度上限
        let now = Instant::now();
        let due = (work.elapsed().as_secs_f64() * rest).max((read - before) / limit);
        debt = (debt + due - (now - last).as_secs_f64()).clamp(0.0, 2.0);
        last = now;
        if debt > 0.02 {
            tokio::time::sleep(Duration::from_secs_f64(debt)).await;
        }
    }
    drop(src);
    let end = Instant::now() + Duration::from_secs(5);
    while !child.ended() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let m = meter.ok_or("無法解碼")?;
    // 解碼到一半被結束時，只量到前面；當成量好的，後面大聲的地方就會破音
    if child.failed() {
        return Err(Stop::Bad("解碼中斷".into()));
    }
    Ok(m)
}

/// WAV 的檔頭。
#[derive(Default)]
struct Head {
    rate: u32,
    channels: usize,
    mask: u32,
}

impl Head {
    /// 讀完檔頭後把它從 `b` 拿掉；還不完整時回傳假。
    fn read(&mut self, b: &mut Vec<u8>) -> std::result::Result<bool, Stop> {
        let n = |i: usize, len: usize| b.get(i..i + len).map(|x| x.iter().rev().fold(0u32, |a, v| a << 8 | u32::from(*v)));
        let mut at = 12;
        while let (Some(id), Some(size)) = (b.get(at..at + 4), n(at + 4, 4)) {
            if id == b"data" {
                if self.rate == 0 || self.channels == 0 || self.channels > 32 {
                    return Err(Stop::Bad("無法解碼".into()));
                }
                b.drain(..at + 8);
                return Ok(true);
            }
            if id == b"fmt " {
                let (Some(c), Some(r), Some(bits)) = (n(at + 10, 2), n(at + 12, 4), n(at + 22, 2)) else { return Ok(false) };
                if bits != 32 {
                    return Err(Stop::Bad("解碼格式不對".into()));
                }
                (self.channels, self.rate) = (c as usize, r);
                if size >= 40 {
                    let Some(m) = n(at + 28, 4) else { return Ok(false) };
                    self.mask = m;
                }
            }
            at = at.saturating_add(8).saturating_add(size as usize);
            if at > 1 << 16 {
                return Err(Stop::Bad("解碼格式不對".into()));
            }
        }
        Ok(false)
    }
}

type Source = Box<dyn AsyncRead + Send + Unpin>;

/// mpv 的 `pcm` 輸出只會寫到檔案，所以給它一條管道，不在硬碟上留下東西。
#[cfg(unix)]
async fn pipe(mpv: &Path, mut args: Vec<String>, song: String, _first: Duration) -> std::result::Result<(Mpv, Source), Stop> {
    args.extend(["--ao-pcm-file=/dev/stdout".into(), "--".into(), song]);
    let (child, out) = Mpv::decode(mpv, &args).map_err(|e| Stop::Tool(e.to_string()))?;
    let out = tokio::process::ChildStdout::from_std(out.ok_or("沒有輸出")?)?;
    Ok((child, Box::new(out)))
}

#[cfg(windows)]
async fn pipe(mpv: &Path, mut args: Vec<String>, song: String, first: Duration) -> std::result::Result<(Mpv, Source), Stop> {
    let name = format!(r"\\.\pipe\rondo-pcm-{}-{:016x}", std::process::id(), fastrand::u64(..));
    let server = tokio::net::windows::named_pipe::ServerOptions::new().access_outbound(false).first_pipe_instance(true).in_buffer_size(1 << 18).create(&name)?;
    args.extend([format!("--ao-pcm-file={name}"), "--".into(), song]);
    let (mut child, _) = Mpv::decode(mpv, &args).map_err(|e| Stop::Tool(e.to_string()))?;
    // 開不了的檔案不會連上來，mpv 會直接結束
    let end = Instant::now() + first;
    while timeout(Duration::from_millis(50), server.connect()).await.is_err() {
        if child.ended() || Instant::now() > end {
            return Err(Stop::Bad("無法解碼".into()));
        }
    }
    Ok((child, Box::new(server)))
}

// ---------- 每首歌的增益 ----------

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS au_loud(path TEXT PRIMARY KEY, mtime REAL, size INT, tag_track REAL, tag_track_peak REAL, tag_album REAL, tag_album_peak REAL,
  lufs REAL, peak REAL, hist BLOB, err TEXT, at REAL);
";
/// 這筆結果是不是量自現在這個檔案；容許的誤差和掃描時相同。以前存下的離譜峰值當作還沒量，會自己重量；
/// 只照標籤、沒有解碼過，標籤卻離譜的也是（數字和 `Gains::sane` 相同）。
pub(crate) const SAME: &str = concat!("a.path=f.path AND a.size=f.size AND abs(a.mtime-f.mtime)<1e-5 AND ifnull(a.peak,0)<=", most!(),
    " AND NOT(a.hist IS NULL AND a.err IS NULL AND ifnull(abs(a.tag_track)>30 OR abs(a.tag_album)>30 OR a.tag_track>0 AND a.tag_track_peak>4 OR a.tag_album>0 AND a.tag_album_peak>4,0))");
/// 解不開的檔案隔這麼久再試一次。
const RETRY: f64 = 7.0 * 86400.0;

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA).map_err(|e| e.to_string())
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    Off,
    Track,
    Album,
    /// 整張連播時用專輯，其他用歌曲
    Auto,
}

impl Mode {
    const ALL: [(Self, &'static str); 4] = [(Self::Off, "off"), (Self::Track, "track"), (Self::Album, "album"), (Self::Auto, "auto")];

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|m| m.0 == self).map_or("off", |m| m.1)
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().find(|m| m.1 == s).map(|m| m.0)
    }
}

/// 一首歌套用的增益。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Level {
    /// 還不知道響度時沒有，照原本的音量播
    pub db: Option<f64>,
    /// 依專輯時是哪一張
    pub album: Option<i64>,
    /// 數值來自檔案的 tag，而不是自己分析的
    pub tag: bool,
    /// 為了不削波而少加了
    pub capped: bool,
    /// 加到這裡，峰值剛好是滿刻度
    pub top: f64,
    /// 等化器連前級最多還會加大聲多少；前級是手動設的才可能大於 0
    pub over: f64,
    /// 沒算進整張峰值的這首（沒分析成功，或播到一半才量好）自己最多加到這裡，比 `top` 低時才有。下一首不沿用
    pub own: Option<f64>,
}

impl Level {
    /// 實際套用的增益。
    pub fn gain(&self) -> Option<f64> {
        let top = ((self.own.unwrap_or(self.top) - self.over) * 100.0).floor() / 100.0;
        self.db.map(|d| if self.over > 0.0 || self.own.is_some() { d.min(top) } else { d })
    }

    pub fn json(&self) -> Value {
        json!({"db": self.gain(), "by": if self.album.is_some() { "album" } else { "track" }, "from": self.db.map(|_| if self.tag { "tag" } else { "scan" }), "capped": self.capped || self.gain() < self.db})
    }

    /// 濾鏡鏈裡屬於音量平衡的一段。不知道響度時也留著這一段，整張專輯的輸出格式才會一致，換曲不會中斷。
    pub fn stage(&self) -> String {
        format!("volume=volume={:.2}dB:precision=double", self.gain().unwrap_or(0.0))
    }
}

/// 前後各是哪一首，用來判斷是不是整張連播。
#[derive(Clone, Copy, Debug)]
pub struct Around {
    pub prev: Option<i64>,
    pub id: i64,
    pub next: Option<i64>,
}

/// 資料庫裡一首歌的響度資料。
#[derive(Clone, Debug, Default)]
struct Entry {
    /// 有對得上檔案的結果，包含解不開的
    known: bool,
    dur: f64,
    tag: tags::Gains,
    lufs: Option<f64>,
    peak: Option<f64>,
    hist: Option<Hist>,
    failed: bool,
}

const COLS: &str = "t.dur,a.path IS NOT NULL,a.tag_track,a.tag_track_peak,a.tag_album,a.tag_album_peak,a.lufs,a.peak,a.hist,a.err IS NOT NULL";

impl Entry {
    fn load(r: &Row) -> rusqlite::Result<Self> {
        let hist: Option<Vec<u8>> = r.get(8)?;
        Ok(Self {
            dur: r.get::<_, Option<f64>>(0)?.unwrap_or(0.0),
            known: r.get(1)?,
            tag: tags::Gains { track: r.get(2)?, track_peak: r.get(3)?, album: r.get(4)?, album_peak: r.get(5)?, seconds: 0.0 }.sane(),
            lufs: r.get(6)?,
            peak: r.get(7)?,
            hist: hist.map(|b| Hist::unpack(&b)),
            failed: r.get(9)?,
        })
    }

    /// 量過的峰值比較準，沒有才用 tag 的。
    fn peak(&self) -> Option<f64> {
        self.peak.or(self.tag.track_peak)
    }

    fn track(&self) -> Level {
        let quiet = self.known && !self.failed && self.hist.is_some() && self.lufs.is_none();
        let (db, tag) = match (self.tag.track, self.lufs) {
            (Some(g), _) => (Some(g), true),
            (None, Some(l)) => (Some(TARGET - l), false),
            // 太短或完全安靜，沒有響度可言
            (None, None) => (quiet.then_some(0.0), false),
        };
        limit(db, self.peak(), tag, None)
    }
}

/// 加了之後最高點不可以超過滿刻度；不知道峰值時只減不加。
fn limit(db: Option<f64>, peak: Option<f64>, tag: bool, album: Option<i64>) -> Level {
    let top = peak.map_or(0.0, |p| if p > 0.0 { -20.0 * p.log10() } else { 0.0 });
    let capped = db.is_some_and(|d| d > top);
    // 往下取到 0.01 dB，不會因為進位而超過
    Level { db: db.map(|d| if capped { (top * 100.0).floor() / 100.0 } else { crate::text::round2(d) } + 0.0), album, tag, capped, top, over: 0.0, own: None }
}

/// 整張專輯一起的增益；還沒全部分析完就沒有，才不會播到一半改變大小聲。
fn album(id: i64, list: &[Entry], this: &Entry) -> Level {
    let peaks = |f: fn(&Entry) -> Option<f64>| list.iter().try_fold(0f64, |m, e| if e.failed { Some(m) } else { f(e).map(|p| m.max(p)) });
    if list.iter().all(|e| e.tag.album.is_some()) {
        return limit(this.tag.album, this.tag.album_peak.or_else(|| peaks(Entry::peak)), true, Some(id));
    }
    let good: Vec<&Entry> = list.iter().filter(|e| !e.failed).collect();
    let whole: Option<Hist> = good.iter().try_fold(Hist::default(), |mut h, e| {
        h.join(e.hist.as_ref()?);
        Some(h)
    });
    let loud = match whole {
        Some(h) => h.loudness(),
        // 有些只有 tag：沒有分布可以合併，改依長度平均
        None => {
            let (mut sum, mut len) = (0.0, 0.0);
            for e in &good {
                let Some(l) = e.lufs.or(e.tag.track.map(|g| TARGET - g)) else { continue };
                (sum, len) = (sum + e.dur.max(0.1) * energy(l), len + e.dur.max(0.1));
            }
            (len > 0.0).then(|| lufs(sum / len))
        }
    };
    if list.iter().any(|e| !e.known) || good.is_empty() {
        return Level { album: Some(id), ..Level::default() };
    }
    limit(Some(loud.map_or(0.0, |l| TARGET - l)), peaks(Entry::peak), false, Some(id))
}

/// 沒有專輯標籤、多半也沒有曲號的，只是放在同一個資料夾的散檔，不是一張專輯。
fn loose(db: &Connection, album: i64) -> rusqlite::Result<bool> {
    let all: Vec<(Option<i64>, String)> = db.prepare_cached("SELECT no,path FROM tracks WHERE album_id=?")?.query_map([album], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    // 「01.wav」「Track01」「歌手 - 01 - 歌名」「A1 歌名」：讀不出曲號，但有號碼、前面的字一樣的也算
    let (mut numbered, mut same) = (0, HashMap::<&str, usize>::new());
    for (no, path) in &all {
        let name = Path::new(path).file_stem().and_then(|n| n.to_str()).unwrap_or_default();
        if no.is_some_and(|n| n > 0) {
            numbered += 1;
        } else if let Some(at) = name.find(char::is_numeric) {
            *same.entry(&name[..at]).or_default() += 1;
        }
    }
    numbered += same.into_values().filter(|n| *n > 1).sum::<usize>();
    // 散檔裡也會有幾首的歌名剛好是數字開頭，所以看過半
    if all.len() < 2 || numbered * 2 >= all.len() {
        return Ok(false);
    }
    db.prepare_cached("SELECT NOT EXISTS(SELECT 1 FROM tracks t JOIN files f ON f.id=t.id WHERE t.album_id=?1 AND CASE WHEN json_valid(f.tags,2) THEN f.tags->>'$.album' END>'')
        AND NOT EXISTS(SELECT 1 FROM tracks t JOIN lb_edit e ON e.kind='track' AND e.key=t.path AND e.field IN ('album','into') WHERE t.album_id=?1)
        AND NOT EXISTS(SELECT 1 FROM albums a JOIN lb_edit e ON e.kind='album' AND e.key=a.key AND e.field='title' WHERE a.id=?1)")?.query_row([album], |r| r.get(0))
}

/// 這首歌要用的增益。`last` 是正在播的那一首的結果：同一張專輯接著播時沿用，中途才分析好也不會突然變大聲。
pub fn level(db: &Connection, mode: Mode, at: Around, last: Option<&Level>) -> Result<Option<Level>> {
    if mode == Mode::Off {
        return Ok(None);
    }
    let one = format!("SELECT {COLS},t.album_id FROM tracks t LEFT JOIN files f ON f.path=t.path LEFT JOIN au_loud a ON {SAME} WHERE t.id=?");
    let Some((this, aid)) = db.prepare_cached(&one).and_then(|mut q| q.query_row([at.id], |r| Ok((Entry::load(r)?, r.get::<_, Option<i64>>(10)?))).optional()).map_err(|e| e.to_string())? else {
        return Ok(Some(Level::default()));
    };
    let Some(aid) = aid.filter(|_| mode != Mode::Track) else { return Ok(Some(this.track())) };
    if mode == Mode::Auto {
        let order = lib::ids(db, "SELECT id FROM tracks WHERE album_id=? ORDER BY disc,no,title", vec![aid.into()])?;
        let spot = |id: i64| order.iter().position(|x| *x == id);
        let here = spot(at.id);
        let whole = here.is_some_and(|i| at.prev.and_then(spot).is_some_and(|p| p + 1 == i) || at.next.and_then(spot) == Some(i + 1));
        if !whole {
            return Ok(Some(this.track()));
        }
    }
    if loose(db, aid).map_err(|e| e.to_string())? {
        return Ok(Some(this.track()));
    }
    let all = format!("SELECT {COLS} FROM tracks t LEFT JOIN files f ON f.path=t.path LEFT JOIN au_loud a ON {SAME} WHERE t.album_id=?");
    let list: Vec<Entry> = db.prepare_cached(&all).and_then(|mut q| q.query_map([aid], Entry::load)?.collect()).map_err(|e| e.to_string())?;
    let new = album(aid, &list, &this);
    let top = new.top;
    let mut level = last.filter(|l| (!new.tag || l.db.is_none()) && l.album == Some(aid)).cloned().unwrap_or(new);
    // 沒算進整張峰值的，最多加到自己的峰值：沒分析成功的看標籤，沒寫就不加大；開始播之後才量好的（整張的上限變低了）看量到的
    let late = top < level.top && this.peak().is_some();
    level.own = (this.failed || late).then(|| limit(None, this.peak().or(this.tag.album_peak), false, None).top + 0.0).filter(|own| *own < level.top);
    Ok(Some(level))
}

// ---------- 背景分析 ----------

/// 背景分析需要外面提供的東西。
pub trait Desk: Send + Sync + 'static {
    /// 現在可以用多快；`urgent` 表示馬上就要播的這一首
    fn pace(&self, urgent: bool) -> Pace;
    /// 接下來要播的歌
    fn upcoming(&self) -> Vec<i64>;
    /// 進度有變；參數為真時是剛分析好一首
    fn changed(&self, done: bool);
    /// 算正在播的這首的波形可以用多快
    fn now(&self) -> Pace {
        self.pace(true)
    }
    /// 趁沒有人用的時候，補整個音樂庫的波形可以用多快
    fn spare(&self) -> Pace {
        Pace::Stop
    }
    /// 畫面在等的這首，波形好了
    fn waved(&self, _id: i64) {}
}

#[derive(Clone, Copy, Debug, Default)]
struct Count {
    done: i64,
    total: i64,
    failed: i64,
}

/// 音量平衡的設定與背景分析。
pub struct Loudness {
    pub(crate) db: Arc<Db>,
    pub(crate) mpv: PathBuf,
    mode: Mutex<Mode>,
    paused: AtomicBool,
    pub(crate) quit: AtomicBool,
    /// 正在分析，沒有在等
    pub(crate) busy: AtomicBool,
    /// 正在算目前這首的波形，分析先等一下
    pub(crate) rush: AtomicBool,
    pub(crate) waves: Waves,
    count: Mutex<Count>,
    pub(crate) desk: OnceLock<Box<dyn Desk>>,
    turn: Mutex<()>,
    wake: Condvar,
    pub(crate) calls: AtomicUsize,
    /// 檔案可能變了，數量要重算
    stale: AtomicBool,
}

struct Job {
    path: String,
    mtime: f64,
    size: i64,
    /// 之前解不開，這次是重試
    again: bool,
}

impl Loudness {
    pub fn open(db: Arc<Db>, mpv: PathBuf) -> Result<Arc<Self>> {
        let saved = db.read(|db| {
            init(db)?;
            Ok(lib::kv_get(db, "loudness").unwrap_or_default())
        })?;
        Ok(Arc::new(Self {
            waves: Waves::new(db.path()),
            rush: AtomicBool::new(false),
            db,
            mpv,
            mode: Mutex::new(saved["mode"].as_str().and_then(Mode::parse).unwrap_or_default()),
            paused: AtomicBool::new(saved["paused"] == true),
            quit: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            count: Mutex::default(),
            desk: OnceLock::new(),
            turn: Mutex::default(),
            wake: Condvar::new(),
            calls: AtomicUsize::new(0),
            stale: AtomicBool::new(true),
        }))
    }

    pub fn start(self: &Arc<Self>, desk: Box<dyn Desk>) {
        let _ = self.desk.set(desk);
        let me = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("loudness".into()).spawn(move || crate::steady::keep("音量分析", || me.upgrade().is_none_or(|m| m.quit.load(Ordering::SeqCst)), || work(&me)));
        let me = Arc::downgrade(self);
        let _ = std::thread::Builder::new().name("wave".into()).spawn(move || crate::steady::keep("波形", || me.upgrade().is_none_or(|m| m.quit.load(Ordering::SeqCst)), || wave::work(&me)));
    }

    pub fn stop(&self) {
        self.quit.store(true, Ordering::SeqCst);
        self.nudge();
    }

    /// 有新的事情可做：設定改了、掃描完，或換歌了。
    pub fn nudge(&self) {
        let _t = lock(&self.turn);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_all();
    }

    /// 掃描完了。
    pub fn rescanned(&self) {
        self.stale.store(true, Ordering::SeqCst);
        self.waves.rescanned();
        self.nudge();
    }

    pub fn mode(&self) -> Mode {
        *lock(&self.mode)
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub async fn set(&self, mode: Option<Mode>, paused: Option<bool>) -> Result<()> {
        if let Some(m) = mode {
            *lock(&self.mode) = m;
        }
        if let Some(p) = paused {
            self.paused.store(p, Ordering::SeqCst);
        }
        let v = json!({"mode": self.mode().name(), "paused": self.paused()});
        self.db.write(move |db| lib::kv_set(db, "loudness", &v)).await?;
        self.nudge();
        Ok(())
    }

    /// 沒有打開音量平衡就不分析，不讓硬碟白忙。
    pub(crate) fn wanted(&self) -> bool {
        self.mode() != Mode::Off && !self.paused() && !self.quit.load(Ordering::SeqCst)
    }

    pub fn status(&self) -> Value {
        let c = *lock(&self.count);
        json!({"mode": self.mode().name(), "paused": self.paused(), "running": self.busy.load(Ordering::SeqCst), "done": c.done, "total": c.total, "failed": c.failed})
    }

    fn recount(&self) -> Result<()> {
        let sql = format!("SELECT COUNT(*),COUNT(a.path),COUNT(a.err) FROM files f LEFT JOIN au_loud a ON {SAME}");
        let c = self.db.read(|db| db.query_row(&sql, [], |r| Ok(Count { total: r.get(0)?, done: r.get(1)?, failed: r.get(2)? })).map_err(|e| e.to_string()))?;
        *lock(&self.count) = c;
        Ok(())
    }

    /// 還沒分析的下一首。`after` 是上次做到哪裡，依路徑順序走，硬碟不必跳來跳去。
    fn next(&self, after: &str) -> Result<Option<Job>> {
        let sql = format!("SELECT f.path,f.mtime,f.size,a.path IS NOT NULL FROM files f LEFT JOIN au_loud a ON {SAME} WHERE f.path>? AND (a.path IS NULL OR (a.err IS NOT NULL AND a.at<?)) ORDER BY f.path LIMIT 1");
        self.db.read(|db| db.query_row(&sql, params![after, lib::now() - RETRY], job).optional().map_err(|e| e.to_string()))
    }

    fn soon(&self, list: &[i64], skip: &HashSet<String>) -> Result<Option<Job>> {
        let sql = format!("SELECT f.path,f.mtime,f.size,0 FROM tracks t JOIN files f ON f.path=t.path LEFT JOIN au_loud a ON {SAME} WHERE t.id=? AND a.path IS NULL");
        self.db.read(|db| {
            for id in list {
                if let Some(j) = db.query_row(&sql, [id], job).optional().map_err(|e| e.to_string())?.filter(|j| !skip.contains(&j.path)) {
                    return Ok(Some(j));
                }
            }
            Ok(None)
        })
    }

    async fn save(&self, j: &Job, tag: tags::Gains, got: std::result::Result<Option<Measured>, String>) -> Result<()> {
        let (path, mtime, size, at) = (j.path.clone(), j.mtime, j.size, lib::now());
        let bad = got.is_err();
        self.db.write(move |db| {
            let (m, err) = match got {
                Ok(m) => (m, None),
                Err(e) => (None, Some(e)),
            };
            db.execute("INSERT OR REPLACE INTO au_loud VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                       params![path, mtime, size, tag.track, tag.track_peak, tag.album, tag.album_peak, m.as_ref().and_then(|m| m.lufs), m.as_ref().map(|m| m.peak), m.as_ref().map(|m| m.hist.pack()), err, at])
                .map(drop).map_err(|e| e.to_string())
        }).await?;
        let mut c = lock(&self.count);
        c.done += i64::from(!j.again);
        c.failed += i64::from(bad) - i64::from(j.again);
        Ok(())
    }

    /// 等到有事或時間到；真的等滿時回傳真。
    pub(crate) fn rest(&self, seen: usize, t: Duration) -> bool {
        let g = lock(&self.turn);
        drop(self.wake.wait_timeout_while(g, t, |()| self.calls.load(Ordering::SeqCst) == seen));
        self.calls.load(Ordering::SeqCst) == seen
    }
}

fn job(r: &Row) -> rusqlite::Result<Job> {
    Ok(Job { path: r.get(0)?, mtime: r.get(1)?, size: r.get(2)?, again: r.get(3)? })
}

/// 檔案還是掃描時的那一個嗎；磁碟拔掉或檔案改過，都等下次掃描再說。
fn same(j: &Job) -> bool {
    // 整軌裡的一首，大小欄不是檔案大小
    std::fs::metadata(crate::cue::real(&j.path)).is_ok_and(|m| (m.len() as i64 == j.size || crate::cue::is_part(&j.path)) && (lib::mtime(&m) - j.mtime).abs() < 1e-5)
}

/// 開播前還要不要解碼：tag 不齊，或要加大聲卻不知道峰值。
fn needs_audio(t: &tags::Gains) -> bool {
    let short = |g: Option<f64>, peak: Option<f64>| g.is_none_or(|g| g > 0.0 && peak.is_none());
    short(t.track, t.track_peak) || short(t.album, t.album_peak)
}

fn work(me: &Weak<Loudness>) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
    // `skip` 是接下來要播、檔案卻不在的；`did` 是這一輪有沒有做成任何一首；
    // `all` 是整個音樂庫都看過了，換歌、調音量時不必再查一次
    let (mut after, mut skip, mut did, mut all, mut last) = (String::new(), HashSet::new(), false, false, 0);
    loop {
        let Some(me) = me.upgrade() else { return };
        if me.quit.load(Ordering::SeqCst) {
            return;
        }
        let seen = me.calls.load(Ordering::SeqCst);
        let Some(desk) = me.desk.get() else { return };
        // 正在播的那首的波形只要幾秒，先讓它
        let speed = |urgent| if me.rush.load(Ordering::SeqCst) { Pace::Stop } else { desk.pace(urgent) };
        if seen != last {
            last = seen;
            skip.clear();
        }
        if me.stale.swap(false, Ordering::SeqCst) {
            all = false;
            if let Err(e) = me.recount() {
                crate::log(&format!("音量分析：{e}"));
            }
            desk.changed(false);
        }
        if !me.wanted() {
            all = false;
            me.rest(seen, Duration::from_secs(3600));
            continue;
        }
        let found = match me.soon(&desk.upcoming(), &skip) {
            Ok(Some(j)) if speed(true) != Pace::Stop => Ok(Some((j, true))),
            Ok(_) if speed(false) == Pace::Stop => Ok(None),
            Ok(_) if all => Ok(None),
            Ok(_) => me.next(&after).map(|j| j.map(|j| (j, false))),
            Err(e) => Err(e),
        };
        let (j, urgent) = match found {
            Ok(Some(x)) => x,
            Ok(None) if speed(false) == Pace::Stop => {
                // 有人在用，過一下再看
                me.rest(seen, Duration::from_secs(2));
                continue;
            }
            Ok(None) if !after.is_empty() => {
                // 從頭再看一次，補上中間跳過的。一首都沒做成表示檔案不在，例如磁碟拔掉了，隔久一點再看
                after.clear();
                skip.clear();
                all = !did;
                if me.rest(seen, Duration::from_secs(if did { 5 } else { 600 })) {
                    all = false;
                }
                did = false;
                continue;
            }
            Ok(None) => {
                all = true;
                if me.rest(seen, Duration::from_secs(600)) {
                    me.stale.store(true, Ordering::SeqCst);
                }
                continue;
            }
            Err(e) => {
                crate::log(&format!("音量分析：{e}"));
                me.rest(seen, Duration::from_secs(60));
                continue;
            }
        };
        if !same(&j) {
            if urgent { skip.insert(j.path); } else { after = j.path }
            continue;
        }
        let file = Path::new(crate::cue::real(&j.path));
        let mut tag = tags::gains(file);
        let cut = match me.db.read(|db| crate::cue::of(db, &j.path)) {
            Ok(c) if c.is_some() || !crate::cue::is_part(&j.path) => c,
            // 剛好在更新，下次再說
            _ => {
                if urgent { skip.insert(j.path); } else { after = j.path }
                continue;
            }
        };
        if cut.is_some() {
            // 檔案裡寫的是整個檔案的響度，不是這一首的
            tag = tags::Gains { seconds: tag.seconds, ..Default::default() };
        }
        let got = if needs_audio(&tag) {
            me.busy.store(true, Ordering::SeqCst);
            let pace = || if me.wanted() { speed(urgent) } else { Pace::Quit };
            let r = rt.block_on(measure(&me.mpv, file, tag.seconds, cut, &pace));
            me.busy.store(false, Ordering::SeqCst);
            match r {
                Ok(m) => Ok(Some(m)),
                Err(Stop::Bad(e)) => Err(e),
                Err(Stop::Yield) => continue,
                Err(Stop::Tool(e)) => {
                    crate::log(&format!("音量分析無法啟動 mpv：{e}"));
                    me.rest(seen, Duration::from_secs(600));
                    continue;
                }
            }
        } else {
            Ok(None)
        };
        // 量到一半檔案被換掉或磁碟拔掉，結果不能算
        if same(&j) {
            // 都解碼了，波形順便留下
            if let Some(m) = got.as_ref().ok().and_then(Option::as_ref) {
                me.waved(&wave::File { path: j.path.clone(), mtime: j.mtime, size: j.size }, &m.wave);
            }
            if let Err(e) = rt.block_on(me.save(&j, tag, got)) {
                crate::log(&format!("音量分析的結果存不進去：{e}"));
                me.rest(seen, Duration::from_secs(60));
                continue;
            }
            did = true;
            desk.changed(true);
        }
        if !urgent {
            after = j.path;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(lufs: f64, peak: f64) -> Entry {
        let mut h = Hist::default();
        (0..100).for_each(|_| h.add(energy(lufs)));
        Entry { known: true, dur: 10.0, lufs: h.loudness(), peak: Some(peak), hist: Some(h), ..Default::default() }
    }

    #[test]
    fn histogram_survives_storage() {
        let mut h = Hist::default();
        for (e, n) in [(1e-9, 3), (energy(-40.0), 1), (energy(-14.0), 40000), (energy(-13.9), 127), (energy(-13.8), 128), (1e9, 2)] {
            (0..n).for_each(|_| h.add(e));
        }
        assert_eq!(Hist::unpack(&h.pack()), h);
        assert!(h.pack().len() < 1010 && Hist::default().pack().is_empty());
        // 資料庫裡的內容壞掉也不能出錯
        for b in [&[][..], &[1], &[0xff, 0xff, 5], &[0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1]] {
            Hist::unpack(b);
        }
        assert_eq!(Hist::default().loudness(), None);
    }

    #[test]
    fn gain_never_clips() {
        let near = |l: Level, want: f64| assert!((l.db.unwrap() - want).abs() < 0.06, "{l:?} {want}");
        near(entry(-8.0, 1.2).track(), -10.0);
        near(entry(-23.0, 0.1).track(), 5.0);
        let l = entry(-30.0, 0.5).track();
        assert!(l.capped && l.db.unwrap() <= 6.0206 && l.db.unwrap() > 6.0);
        // 手動的前級會再加大聲時，先扣掉；原本就夠小聲的不動
        let over = |l: Level, over| Level { over, ..l };
        assert!((over(l.clone(), 2.0).gain().unwrap() - 4.01).abs() < 0.02 && over(l.clone(), 2.0).json()["capped"] == true);
        assert_eq!(over(entry(-8.0, 0.5).track(), 2.0).gain(), entry(-8.0, 0.5).track().db);
        assert_eq!(over(Entry::default().track(), 2.0).gain(), None);
        // 不知道峰值就不加大聲
        let e = Entry { known: true, tag: tags::Gains { track: Some(4.0), ..Default::default() }, ..Default::default() };
        assert_eq!((e.track().db, e.track().capped, e.track().tag), (Some(0.0), true, true));
        // 平均很小聲但峰值已經超過滿刻度：要再壓低
        assert!(entry(-19.0, 1.5).track().db.unwrap() < -3.5);
        // 沒有分析過和分析失敗的都不猜
        assert_eq!(Entry::default().track().db, None);
        assert_eq!(Entry { known: true, failed: true, ..Default::default() }.track().db, None);
        // 安靜或太短的檔案照原樣
        assert_eq!(Entry { known: true, hist: Some(Hist::default()), peak: Some(0.0), ..Default::default() }.track().db, Some(0.0));
    }

    /// 資料庫裡只有標籤、沒有解碼過的：標籤不夠用的才要重量。兩邊的範圍不同會一直重量，或一直沒有響度。
    #[test]
    fn odd_tags_are_the_same_in_sql() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(&format!("{SCHEMA} CREATE TABLE f(path TEXT,mtime REAL,size INT); INSERT INTO f VALUES('x',1,1)")).unwrap();
        let gains = [-60.0, -30.01, -30.0, -8.0, 0.0, 8.0, 30.0, 30.01, 60.0];
        let peaks = [None, Some(0.001), Some(1.0), Some(4.0), Some(4.01), Some(98.0)];
        let pairs: Vec<(f64, Option<f64>)> = gains.iter().flat_map(|g| peaks.map(|p| (*g, p))).collect();
        let mut n = [0, 0];
        for ((g, p), (ag, ap)) in pairs.iter().flat_map(|a| pairs.iter().map(move |b| (*a, *b))) {
            let tag = tags::Gains { track: Some(g), track_peak: p, album: Some(ag), album_peak: ap, seconds: 0.0 };
            if needs_audio(&tag) {
                continue; // 那時就會解碼
            }
            db.execute("INSERT OR REPLACE INTO au_loud(path,mtime,size,tag_track,tag_track_peak,tag_album,tag_album_peak) VALUES('x',1,1,?,?,?,?)", params![g, p, ag, ap]).unwrap();
            let kept: bool = db.query_row(&format!("SELECT a.path IS NOT NULL FROM f LEFT JOIN au_loud a ON {SAME}"), [], |r| r.get(0)).unwrap();
            assert_eq!(kept, !needs_audio(&tag.sane()), "{tag:?}");
            n[usize::from(kept)] += 1;
        }
        assert!(n[0] > 100 && n[1] > 100, "{n:?}");
    }

    #[test]
    fn album_uses_one_gain() {
        let list = [entry(-10.0, 0.9), entry(-20.0, 0.3), Entry { known: true, failed: true, ..Default::default() }];
        let all: Vec<Level> = list.iter().map(|e| album(7, &list, e)).collect();
        assert!(all.iter().all(|l| *l == all[0]) && all[0].album == Some(7) && !all[0].tag);
        // 兩段等長：能量平均比大聲的低 2.6 dB 左右
        assert!((all[0].db.unwrap() + 5.4).abs() < 0.2, "{:?}", all[0]);
        // 有一首還沒分析完就先不動
        let part = [entry(-10.0, 0.9), Entry::default()];
        assert_eq!(album(7, &part, &part[0]).db, None);
        // 全部都有 tag 就用各自的；一部分有就合起來算
        let tagged = |g: f64| Entry { known: true, dur: 10.0, tag: tags::Gains { track: Some(g), track_peak: Some(0.5), album: Some(-3.0), album_peak: Some(0.5), seconds: 0.0 }, ..Default::default() };
        let l = [tagged(-8.0), tagged(-1.0)];
        assert_eq!((album(7, &l, &l[0]).db, album(7, &l, &l[0]).tag), (Some(-3.0), true));
        let mixed = [tagged(-8.0), entry(-10.0, 0.9)];
        assert!((album(7, &mixed, &mixed[0]).db.unwrap() + 8.0).abs() < 0.1);
    }

    #[test]
    fn surround_and_lfe_weights() {
        let run = |loud: usize| {
            let mut m = Meter::new(48000, 6, 0x3f);
            let x: Vec<f32> = (0..48000).flat_map(|i| (0..6).map(move |c| if c == loud { (f64::from(i) * 997.0 / 48000.0 * 2.0 * PI).sin() as f32 } else { 0.0 })).collect();
            m.feed(&x);
            m.hist.loudness()
        };
        let front = run(0).unwrap();
        assert!((front + 3.0).abs() < 0.1, "滿刻度 997 Hz 是 -3.01 LUFS：{front}");
        assert!((run(4).unwrap() - front - 1.5).abs() < 0.1);
        assert_eq!(run(3), None);
    }

    /// 一次算十六個的和一個一個算的完全相同，零頭、比濾波器短的也是。
    #[test]
    fn wide_peak_is_exact() {
        let mut r = fastrand::Rng::with_seed(1);
        let mut noise = |n: usize| (0..n).map(|_| (r.f32() - 0.5) * 2f32.powi(r.i32(-20..5))).collect::<Vec<_>>();
        for taps in [1, 12, 13, 24, 25] {
            for n in (0..70).chain([1000, 4099]) {
                let (x, h) = (noise(n), noise(taps));
                let one = x.windows(taps).map(|w| w.iter().rev().zip(&h).map(|(a, b)| a * b).sum::<f32>().abs()).fold(0.0, f32::max);
                assert_eq!(loudest(&x, &h).to_bits(), one.to_bits(), "{taps} {n}");
            }
        }
    }

    /// 取樣點都沒到頂，實際波形卻超過的例子。
    #[test]
    fn peak_between_samples() {
        for (rate, freq) in [(44100u32, 11025.0), (96000, 24000.0)] {
            let mut m = Meter::new(rate, 1, 0);
            let x: Vec<f32> = (0..rate).map(|i| (0.8 * (f64::from(i) * freq / f64::from(rate) * 2.0 * PI + PI / 4.0).sin()) as f32).collect();
            x.chunks(1000).for_each(|c| m.feed(c));
            let top = x.iter().fold(0f32, |a, b| a.max(b.abs()));
            assert!(top < 0.6 && (0.78..0.83).contains(&m.peak()), "{rate}：{top} {}", m.peak());
        }
    }
}
