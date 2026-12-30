//! 給 LUMIN 這類網路播放機拿音檔與封面的地方：只在選了播放機時開，只有那一台的位址拿得到音檔，
//! 而且只有現在放在它清單裡的那幾首。重新選一次播放機就換密鑰，以前的網址全部作廢。
//! 封面在同一個區域網路裡、帶對代號的都拿得到：播放機的 App 可能由手機自己來拿圖。
//!
//! 能送原檔就送原檔，一個位元組都不改；播放機不一定認得的換成 WAV，每個取樣和解碼出來的相同。
//! 網址整晚有效：由歌曲編號、檔案的長度與修改時間算出來，不記在別處，所以選著的時候不會過期，Rondo 重開也還能用；
//! 檔案換了，網址就跟著不同。轉檔、暫存、Range 沿用 `stream.rs`，但暫存另外算，和手機互不影響。
use crate::db::lock;
use crate::library as lib;
use crate::remote;
use crate::server::{self as srv, App, Ctx, Reply};
use crate::stream::{self, Grid, Make, Plan, Streams};
use crate::tags::{Codec, Sound};
use axum::extract::State;
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::IntoResponse;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};

type Result<T> = std::result::Result<T, String>;

/// 先試這個連接埠，被占用就往後找；手機遙控用的是 7475 起的十個
pub const PORT: u16 = 7495;
/// 讀檔最多等多久；網路硬碟斷線時，系統可能好幾分鐘才回覆
const SLOW: Duration = Duration::from_secs(10);
/// 送到一半時讀檔可以等久一點：播放機有緩衝，斷掉反而會跳到下一首
const HELD: Duration = Duration::from_secs(30);
/// 剛給的網址，播放機還沒說放進清單也算；`Insert` 逾時的要等它回答才知道
const JUST: Duration = Duration::from_secs(60);
/// 剛開的時候還沒認過播放機手上的清單（Rondo 重開過），先照密鑰給
const FIRST: Duration = Duration::from_secs(30);
/// 播放機同時的連線；超過時切掉最久沒有往來的
const LINES: usize = 64;
/// U2 的上限：PCM 768 kHz、DSD512（48 kHz 倍數的那種也算）
const PCM_TOP: u32 = 768_000;
const DSD_TOP: u32 = 24_576_000;
/// DSD 不能原樣送時換成的取樣率，和在電腦播放時相同
const DSD_RATE: u32 = 176_400;

// ---------- 要送什麼 ----------

/// 播放機可能用的名稱，第一個是沒有說時用的。沒有列在這裡的一律換成 WAV。
fn names(c: Codec) -> &'static [&'static str] {
    match c {
        Codec::Flac => &["audio/flac", "audio/x-flac", "application/flac", "application/x-flac"],
        Codec::Wav => &["audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave"],
        Codec::Aiff => &["audio/aiff", "audio/x-aiff", "audio/aif", "audio/x-aif"],
        Codec::Alac => &["audio/mp4", "audio/x-m4a", "audio/m4a", "audio/alac", "audio/x-alac"],
        Codec::Mp3 => &["audio/mpeg", "audio/mp3", "audio/x-mp3", "audio/x-mpeg", "audio/mpeg3"],
        Codec::Dsf => &["audio/x-dsf", "audio/dsf", "audio/x-dsd", "audio/dsd", "application/x-dsf"],
        Codec::Dff => &["audio/x-dff", "audio/dff", "audio/x-dsdiff", "audio/dsdiff", "audio/x-dsd", "audio/dsd", "application/x-dff"],
        _ => &[],
    }
}

/// 播放機支援清單裡的一項：可以是 MIME，也可以是 `http-get:*:audio/flac:*`，用逗號隔開好幾項也可以。
fn listed(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(',').filter_map(|x| {
        let x = x.trim();
        let m = if x.matches(':').count() == 3 { x.split(':').nth(2)? } else { x };
        Some(m.split(';').next()?.trim().to_ascii_lowercase()).filter(|m| !m.is_empty())
    })
}

/// 播放機認得的名稱；沒有給清單就當作認得。
fn mime(c: Codec, accept: &[String]) -> Option<&'static str> {
    let all = names(c);
    if accept.is_empty() || accept.iter().any(|a| a == "*" || a == "audio/*") {
        return all.first().copied();
    }
    all.iter().find(|n| accept.iter().any(|a| a == *n)).copied()
}

fn ext(c: Codec) -> &'static str {
    match c {
        Codec::Flac => "flac",
        Codec::Wav => "wav",
        Codec::Aiff => "aiff",
        Codec::Alac => "m4a",
        Codec::Mp3 => "mp3",
        Codec::Dsf => "dsf",
        Codec::Dff => "dff",
        _ => "",
    }
}

fn name(c: Codec) -> &'static str {
    match c {
        Codec::Flac => "FLAC",
        Codec::Wav => "WAV",
        Codec::Aiff => "AIFF",
        Codec::Alac => "ALAC",
        Codec::Mp3 => "MP3",
        Codec::Dsf => "DSF",
        Codec::Dff => "DFF",
        Codec::Ape => "APE",
        Codec::WavPack => "WavPack",
        Codec::Aac => "AAC",
        Codec::Vorbis => "Vorbis",
        Codec::Opus => "Opus",
        Codec::Tak => "TAK",
        Codec::Tta => "TTA",
        Codec::Musepack => "Musepack",
        Codec::Wma => "WMA",
        Codec::WmaLossless => "WMA Lossless",
        Codec::Mka | Codec::MkaLossless => "MKA",
        Codec::Sacd => "SACD",
        Codec::Other => "",
    }
}

/// 這個檔案本身能不能原樣送。浮點、另外壓縮過的（ADPCM、DST）外殼看起來一樣，播放機卻不一定解得開。
fn whole(s: &Sound) -> bool {
    let rate = match s.codec {
        Codec::Dsf | Codec::Dff => (1..=DSD_TOP).contains(&s.rate),
        _ => (1..=PCM_TOP).contains(&s.rate),
    };
    let bits = !matches!(s.codec, Codec::Wav | Codec::Aiff) || (9..=32).contains(&s.bits);
    !names(s.codec).is_empty() && rate && bits && (1..=2).contains(&s.channels) && !s.float && !s.packed && !s.swapped
}

/// 換成 WAV 之後的樣子，以及剛好有幾個取樣。
#[derive(Debug, PartialEq)]
struct Wave {
    rate: u32,
    bits: u32,
    channels: u32,
    first: u64,
    /// 檔頭沒有寫準的，要轉完才知道
    frames: Option<u64>,
    jump: bool,
    /// 每個取樣都和解碼出來的相同
    exact: bool,
}

fn wave(s: &Sound, cut: Option<(f64, Option<f64>)>) -> Wave {
    let lossless = matches!(s.codec, Codec::Flac | Codec::Wav | Codec::Aiff | Codec::Alac | Codec::Ape | Codec::WavPack | Codec::Tak | Codec::Tta | Codec::WmaLossless | Codec::MkaLossless) && !s.packed && !s.dsd;
    let rate = match s.rate {
        _ if s.dsd => DSD_RATE,
        0 => 44100,
        // 檔頭寫的可能只有一半，另一半藏在 SBR 裡；本來就是低取樣率的，多一倍也不會少什麼。MKA 裡裝的也可能是這種 AAC
        r if matches!(s.codec, Codec::Aac | Codec::Mka) && r <= 24000 => r * 2,
        r if r > PCM_TOP => if r % 11025 == 0 { 352_800 } else { 384_000 },
        r => r,
    };
    let bits = match s.bits {
        // 不到 16 位元的補到 16，24 以內的補到 24，都只是在後面加零。浮點換成 32 位元整數；有損的解出來是浮點，24 位元已經比它準
        _ if !lossless => 24,
        _ if s.float => 32,
        0..=16 => 16,
        17..=24 => 24,
        _ => 32,
    };
    // AAC 的檔頭寫單聲道時，解出來可能是立體聲
    let channels = if s.channels == 1 && !matches!(s.codec, Codec::Aac | Codec::Mka) { 1 } else { 2 };
    let all = s.frames.filter(|_| s.rate > 0).map(|n| if s.rate == rate { n } else { (u128::from(n) * u128::from(rate) / u128::from(s.rate)) as u64 });
    // CUE 的時間是 1/75 秒的倍數。前一首的結尾和後一首的開頭用同一個算法，才會剛好接上
    let at = |sec: f64| (sec * 75.0).round() as u64 * u64::from(rate) / 75;
    let (first, end) = cut.map_or((0, None), |(a, b)| (at(a), b.map(at)));
    let end = match (end, all) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    // 這兩種外殼的時間只記到千分之一秒，跳過去會差幾十個取樣
    let coarse = matches!(s.codec, Codec::MkaLossless | Codec::WmaLossless);
    // Musepack 解出來的最前面固定多 481 個取樣，檔頭寫的長度不含它：不丟掉的話，曲子接曲子會有空隙，最後一小段也會被切掉
    let late = if s.codec == Codec::Musepack { 481 } else { 0 };
    Wave { rate, bits, channels, first: first + late, frames: end.map(|e| e.saturating_sub(first)), jump: lossless && s.rate == rate && !coarse, exact: lossless && s.rate == rate && s.channels <= 2 && s.channels > 0 && !s.float }
}

/// 音樂庫裡的一首。
#[derive(Clone)]
struct Song {
    path: PathBuf,
    cut: Option<(f64, Option<f64>)>,
    dur: f64,
    rate: u32,
    bits: u32,
    cover: Option<String>,
}

/// 檔案現在的長度與修改時間；換了檔案就會不同。
#[derive(Clone, Copy, PartialEq)]
struct Stamp {
    len: u64,
    at: u128,
}

fn stamp(p: &Path) -> std::io::Result<Stamp> {
    let m = std::fs::metadata(p)?;
    if !m.is_file() {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    let at = m.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    Ok(Stamp { len: m.len(), at })
}

/// 送出去的是什麼。訊號路徑要用。
#[derive(Clone, Debug, PartialEq)]
pub struct Sent {
    /// 不是原檔
    pub converted: bool,
    /// 每個取樣都和原檔解碼出來的相同；原檔直送一定是
    pub exact: bool,
    /// 原本的編碼，認不出來是空的
    pub source: &'static str,
    pub codec: &'static str,
    pub rate: u32,
    /// 有損的格式是 0，DSD 是 1
    pub bits: u32,
    pub channels: u32,
}

impl Sent {
    pub fn json(&self) -> Value {
        json!({"converted": self.converted, "exact": self.exact, "source": self.source, "codec": self.codec, "rate": self.rate, "bits": self.bits, "channels": self.channels})
    }
}

/// 交給播放機的一首歌。
#[derive(Clone, Debug)]
pub struct Fed {
    pub url: String,
    pub mime: &'static str,
    /// 位元組。有損的格式要轉完才知道
    pub size: Option<u64>,
    /// 秒；算得準的時候是取樣數除以取樣率，不是音樂庫裡四捨五入過的
    pub dur: f64,
    /// JPEG，最長邊 900；沒有封面就沒有
    pub cover: Option<String>,
    pub sent: Sent,
}

struct Ready {
    /// 網址上的副檔名
    end: &'static str,
    stamp: Stamp,
    plan: Arc<Plan>,
    sent: Sent,
    dur: f64,
}

/// 決定送什麼。`want` 是網址上的副檔名；還沒有網址時由播放機的清單決定。
fn ready(s: &Song, sound: &Sound, st: Stamp, want: Option<&str>, accept: &[String], cap: u64) -> Result<Ready> {
    let mut sound = *sound;
    if sound.codec == Codec::Other && sound.rate == 0 {
        (sound.rate, sound.bits) = (s.rate, s.bits);
    }
    let id = |how: &str| stream::hex(&format!("{}|{}|{}|{:?}|{how}", s.path.display(), st.len, st.at, s.cut));
    let secs = sound.frames.filter(|_| sound.rate > 0).map(|n| n as f64 / f64::from(sound.rate));
    let label = json!({"codec": name(sound.codec), "converted": false});
    let raw = s.cut.is_none() && whole(&sound);
    // 播放機沒有列 WAV 也只能送 WAV，所以原檔就是 WAV 的照送
    let fine = mime(sound.codec, accept).or(names(sound.codec).first().copied().filter(|_| sound.codec == Codec::Wav || want.is_some()));
    if let (true, Some(kind), true) = (raw, fine, want.is_none_or(|w| w == ext(sound.codec))) {
        let plan = Plan { path: s.path.clone(), cut: None, len: st.len, make: None, kind, total: Some(st.len), room: 0, key: id("0"), label, grid: None };
        let bits = if sound.codec == Codec::Mp3 { 0 } else { sound.bits };
        let sent = Sent { converted: false, exact: true, source: name(sound.codec), codec: name(sound.codec), rate: sound.rate, bits, channels: sound.channels };
        return Ok(Ready { end: ext(sound.codec), stamp: st, plan: Arc::new(plan), sent, dur: secs.unwrap_or(s.dur) });
    }
    // SACD 的一首：播放機能播 DSD 就給原樣的 DSD
    if let (Codec::Sacd, Some((a, Some(b))), Some(kind), true) = (sound.codec, s.cut, mime(Codec::Dsf, accept), want.is_none_or(|w| w == "dsf")) {
        let n = ((b - a) * 75.0).round().max(0.0) as u64;
        let total = crate::sacd::dsf::size(n);
        if n > 0 && total <= cap / 2 {
            let plan = Plan { path: s.path.clone(), cut: s.cut, len: st.len, make: Some(Make::Dsf), kind, total: Some(total), room: total, key: id("dsf"), label, grid: Some(Grid { first: 0, jump: true, least: 0 }) };
            let sent = Sent { converted: true, exact: true, source: "SACD", codec: "DSF", rate: sound.rate, bits: 1, channels: 2 };
            return Ok(Ready { end: "dsf", stamp: st, plan: Arc::new(plan), sent, dur: n as f64 / 75.0 });
        }
    }
    let w = wave(&sound, s.cut);
    let make = Make::Wave { rate: w.rate, bits: w.bits, channels: w.channels };
    let unit = u64::from(w.bits / 8 * w.channels);
    let total = w.frames.map(|n| 44 + n * unit + ((n * unit) & 1));
    let dur = w.frames.map_or(s.dur, |n| n as f64 / f64::from(w.rate));
    // WAV 自己有 4 GB 的上限；一首也不能占掉一半以上的暫存，不然現在這首和下一首放不下
    let limit = (cap / 2).min(u64::from(u32::MAX) - 1024);
    let least = if w.frames.is_none() && sound.codec != Codec::Mp3 { (s.dur * 0.98 - 2.0).max(0.0) as u64 * make.per_second() } else { 0 };
    let (make, total, grid, mime) = if total.unwrap_or(make.total(dur)) <= limit {
        (make, total, Some(Grid { first: w.first, jump: w.jump || sound.codec == Codec::Sacd, least }), mime(Codec::Wav, accept).unwrap_or("audio/wav"))
    } else {
        let make = Make::Mp3(320);
        (make, w.frames.map(|_| make.total(dur)), None, mime(Codec::Mp3, accept).unwrap_or("audio/mpeg"))
    };
    let guess = total.unwrap_or(make.total(dur));
    if guess > limit {
        return Err("這首歌太長，無法轉檔".into());
    }
    if want.is_some_and(|w| w != made(make)) {
        return Err("找不到這首歌".into());
    }
    let room = total.unwrap_or(guess.saturating_mul(3).saturating_add(32 << 20).min(cap / 2));
    let sent = if let Make::Wave { rate, bits, channels } = make {
        Sent { converted: true, exact: w.exact, source: name(sound.codec), codec: "WAV", rate, bits, channels }
    } else {
        Sent { converted: true, exact: false, source: name(sound.codec), codec: "MP3", rate: 48000, bits: 0, channels: 2 }
    };
    let plan = Plan { path: s.path.clone(), cut: s.cut, len: st.len, make: Some(make), kind: mime, total, room, key: id(&format!("{make:?}")), label, grid };
    Ok(Ready { end: made(make), stamp: st, plan: Arc::new(plan), sent, dur })
}

struct Found {
    ready: Arc<Ready>,
    cover: Option<String>,
    /// 網址上的代號
    token: String,
}

fn made(m: Make) -> &'static str {
    if matches!(m, Make::Mp3(_)) { "mp3" } else { "wav" }
}

// ---------- 開與關 ----------

/// 選了播放機時才有。
struct On {
    to: IpAddr,
    at: SocketAddr,
    stop: watch::Sender<bool>,
    lines: Lines,
    streams: Arc<Streams>,
    accept: Vec<String>,
    /// 網址的密鑰，存在 `kv` 的 `feed`；重開之後播放機清單裡的網址還能用
    key: String,
    /// 算好的，用網址上的代號找。只是省得每次重看檔案，沒有也算得出來
    ready: HashMap<String, (i64, Arc<Ready>)>,
    /// 什麼時候給過這個代號、什麼時候開的，見 `Feed::given`
    told: HashMap<String, Instant>,
    since: Instant,
    /// 網路不見過，回來後要重新聽
    lost: bool,
}

pub struct Feed {
    dir: PathBuf,
    mpv: PathBuf,
    on: Mutex<Option<On>>,
    ops: tokio::sync::Mutex<()>,
    asked: AtomicU64,
    /// 這次新做或換過的密鑰；可能還沒存到，存不進去時這次開著的時候還是用新的
    fresh: Mutex<Option<String>>,
    /// 同時等硬碟的數量；沒有回應的網路硬碟不能把執行緒用光
    disk: Arc<Semaphore>,
}

/// 這台電腦要連到 `to` 時用哪個位址。只是問系統，不會送出任何封包。
fn here(to: IpAddr) -> std::io::Result<IpAddr> {
    let any: IpAddr = if to.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
    let s = UdpSocket::bind((any, 0))?;
    s.connect((to, 9))?;
    let ip = s.local_addr()?.ip();
    if ip.is_unspecified() { Err(std::io::ErrorKind::AddrNotAvailable.into()) } else { Ok(ip) }
}

async fn listener(ip: IpAddr, first: Option<u16>) -> std::io::Result<TcpListener> {
    let mut last = std::io::Error::from(std::io::ErrorKind::AddrInUse);
    for port in first.into_iter().chain(PORT..PORT + 10).chain([0]) {
        match TcpListener::bind((ip, port)).await {
            Ok(l) => return Ok(l),
            Err(e) => last = e,
        }
    }
    Err(last)
}

impl Feed {
    pub fn new(data: &Path, mpv: PathBuf) -> Self {
        // 放在手機那份的裡面：當掉之後直接退回沒有這個功能的舊版，舊版開啟時也會清掉
        let dir = data.join("stream").join("feed");
        // 上次留下的暫存
        let _ = std::fs::remove_dir_all(&dir);
        Self { dir, mpv, on: Mutex::new(None), ops: Default::default(), asked: AtomicU64::new(0), fresh: Mutex::default(), disk: Arc::new(Semaphore::new(16)) }
    }

    /// 開始給這台播放機拿音檔。`accept` 是它說自己支援的格式，沒有就給空的。回傳網址的開頭，見 `base`。
    /// 已經開著而且是同一台，只換清單。
    pub async fn open(&self, app: &Arc<App>, to: IpAddr, accept: &[String]) -> Result<String> {
        let _one = self.ops.lock().await;
        let to = to.to_canonical();
        let accept: Vec<String> = accept.iter().flat_map(|a| listed(a)).collect();
        if let Some(on) = lock(&self.on).as_mut().filter(|on| on.to == to) {
            if on.accept != accept {
                on.ready.clear();
            }
            on.accept = accept;
            return Ok(base(on.at));
        }
        self.close();
        let ip = here(to).map_err(|e| format!("找不到連到播放機的網路：{e}"))?;
        let l = listener(ip, None).await.map_err(|e| format!("給播放機的連接埠開不起來：{e}"))?;
        let at = l.local_addr().map_err(|e| e.to_string())?;
        let now = lock(&self.fresh).clone();
        let key = match now { Some(k) => k, None => key(app).await? };
        let streams = Arc::new(Streams::far(self.dir.clone(), self.mpv.clone())?);
        let lines = Lines::default();
        let stop = serve(app, l, to, lines.clone());
        self.asked.store(0, SeqCst);
        *lock(&self.on) = Some(On { to, at, stop, lines, streams: streams.clone(), accept, key, ready: HashMap::new(), told: HashMap::new(), since: Instant::now(), lost: false });
        // 不抓著 App，結束時才放得掉
        let app = Arc::downgrade(app);
        tokio::spawn(async move {
            for n in 1u64.. {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let Some(app) = app.upgrade() else { return };
                if !lock(&app.feed.on).as_ref().is_some_and(|on| Arc::ptr_eq(&on.streams, &streams)) {
                    return;
                }
                streams.tick();
                if n % 3 == 0 {
                    app.feed.mend(&app, n % 15 == 0).await;
                }
            }
        });
        Ok(base(at))
    }

    /// 換一把密鑰：又選了一次播放機，以前給過的網址都不能再用。下次開的時候才用新的。
    /// 正在掃描時寫入要排很久，不等它。
    pub async fn renew(&self, app: &Arc<App>) {
        let Ok(k) = remote::random::<16>().map(|b| remote::hex(&b)) else { return };
        *lock(&self.fresh) = Some(k.clone());
        let v = json!({"key": k});
        app.db.post(move |db| lib::kv_set(db, "feed", &v));
    }

    /// 這個網址是不是用現在這把密鑰給的；播放機手上可能還有以前的清單。
    pub fn ours(&self, token: &str) -> bool {
        token.len() == 32 && lock(&self.on).as_ref().is_some_and(|on| same(&token[..4], &mark(&on.key)))
    }

    /// 當作已經過了這麼久（測試用）。
    #[doc(hidden)]
    pub fn age(&self, by: Duration) {
        if let Some(on) = lock(&self.on).as_mut() {
            let back = |t: Instant| t.checked_sub(by).unwrap_or(t);
            on.since = back(on.since);
            on.told.values_mut().for_each(|t| *t = back(*t));
        }
    }

    /// 這個網址現在該不該給：在播放機的清單裡，或剛交給它。
    /// 斷線時從最後一次問到它的時候算，那之前剛給的還不知道它放進去沒有。
    fn given(&self, app: &App, token: &str, path: &str) -> bool {
        let Some((there, last)) = app.player.far_holds(path) else { return true };
        there || lock(&self.on).as_ref().is_some_and(|on| on.since.elapsed() < FIRST || on.told.get(token).is_some_and(|t| *t + JUST >= last))
    }

    /// 不再給任何人，正在抓的也切斷，暫存清掉。
    pub fn close(&self) {
        let Some(on) = lock(&self.on).take() else { return };
        on.stop.send_replace(true);
        lock(&on.lines).iter().for_each(|l| { l.cut.send_replace(true); });
        on.streams.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    /// 網址的開頭（`http://192.168.1.5:7495`）；沒開是 None。電腦換了位址時會自己換到新的，
    /// 和之前拿到的不同，就要把播放機清單裡的網址換掉。
    pub fn base(&self) -> Option<String> {
        lock(&self.on).as_ref().map(|on| base(on.at))
    }

    /// 開了之後播放機來要過幾次。叫它播了卻一直是 0，多半是防火牆擋住。
    pub fn asked(&self) -> u64 {
        self.asked.load(SeqCst)
    }

    /// 暫存用掉的空間與份數。
    pub fn usage(&self) -> (u64, usize) {
        lock(&self.on).as_ref().map_or((0, 0), |on| on.streams.usage())
    }

    /// 改暫存上限（測試用）。
    pub fn limit(&self, cap: u64) {
        if let Some(on) = lock(&self.on).as_mut() {
            on.streams.limit(cap);
            on.ready.clear();
        }
    }

    /// 位址變了就換到新的。正在抓的不切斷：網路只是閃一下時，原本的連線會自己接回來。
    async fn mend(&self, app: &Arc<App>, knock: bool) {
        let _one = self.ops.lock().await;
        let Some((to, at, lost, lines)) = lock(&self.on).as_ref().map(|on| (on.to, on.at, on.lost, on.lines.clone())) else { return };
        let Ok(ip) = here(to) else {
            if let Some(on) = lock(&self.on).as_mut() {
                on.lost = true;
            }
            return;
        };
        if ip == at.ip() && !lost {
            // 位址沒變也可能已經沒在聽了（電腦睡醒、網路卡重新啟動），偶爾自己敲一下門
            if !knock || matches!(tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(at)).await, Ok(Ok(_))) {
                return;
            }
        }
        if let Some(on) = lock(&self.on).as_ref() {
            on.stop.send_replace(true);
        }
        // 等原本的放開，才拿得回同一個連接埠
        let mut got = TcpListener::bind((ip, at.port())).await;
        for _ in 0..20 {
            if got.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            got = TcpListener::bind((ip, at.port())).await;
        }
        let got = match got {
            Ok(l) => Ok(l),
            Err(_) => listener(ip, None).await,
        };
        let fresh = got.and_then(|l| Ok((l.local_addr()?, l)));
        let mut on = lock(&self.on);
        let Some(on) = on.as_mut() else { return };
        match fresh {
            Ok((at, l)) => (on.at, on.stop, on.lost) = (at, serve(app, l, to, lines), false),
            Err(e) => {
                if !on.lost {
                    crate::log(&format!("給播放機的連接埠開不起來：{e}"));
                }
                on.lost = true; // 下次再試
            }
        }
    }

    /// 這首歌的網址與內容。只看檔案，不會開始轉檔；快要播的用 `ahead`。
    pub async fn song(&self, app: &Arc<App>, id: i64) -> Result<Fed> {
        let f = self.find(app, id, None).await?;
        let mut on = lock(&self.on);
        let on = on.as_mut().ok_or(CLOSED)?;
        let (r, token) = (f.ready, f.token);
        if on.told.len() > 4000 {
            on.told.retain(|_, t| t.elapsed() < JUST);
        }
        on.told.insert(token.clone(), Instant::now());
        let cover = f.cover.filter(|h| is_cover(h)).map(|h| format!("{}/{}/{h}.jpg", base(on.at), token_of(&on.key, &format!("cover|{h}"))));
        Ok(Fed { url: format!("{}/{token}/{id}.{}", base(on.at), r.end), mime: r.plan.kind, size: r.plan.total, dur: r.dur, cover, sent: r.sent.clone() })
    }

    /// 現在這首與接下來要播的，照順序，最多三首：要轉檔的先轉好，暫存不夠時最後才清。換歌時再叫一次。
    pub async fn ahead(&self, app: &Arc<App>, ids: &[i64]) {
        let mut plans = Vec::new();
        for id in ids.iter().take(3) {
            if let Ok(f) = self.find(app, *id, None).await {
                plans.push(f.ready.plan.clone());
            }
        }
        if let Some(on) = lock(&self.on).as_ref() {
            on.streams.pin(&plans);
        }
    }

    async fn disk<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
        let turn = tokio::time::timeout(SLOW, self.disk.clone().acquire_owned()).await.map_err(|_| STILL)?.map_err(|e| e.to_string())?;
        stream::in_time(Some(SLOW), move || {
            let _turn = turn;
            f()
        }).await.map_err(|_| STILL.into())
    }

    /// 查出要送什麼，以及網址上的代號。`want` 是網址上的副檔名。
    async fn find(&self, app: &Arc<App>, id: i64, want: Option<&str>) -> Result<Found> {
        let song = app.query(move |db| song(db, id)).await?.ok_or("找不到這首歌")?;
        let (key, accept, cap) = lock(&self.on).as_ref().map(|on| (on.key.clone(), on.accept.clone(), on.streams.cap())).ok_or(CLOSED)?;
        let path = song.path.clone();
        let st = self.disk(move || stamp(&path)).await?.map_err(|_| "找不到這個檔案")?;
        let token = |end: &str| token_of(&key, &format!("{id}|{}|{}|{:?}|{end}", st.len, st.at, song.cut));
        if let Some(end) = want {
            let token = token(end);
            if let Some(ready) = lock(&self.on).as_ref().and_then(|on| on.ready.get(&token).cloned()) {
                let ready = ready.1;
                return Ok(Found { ready, cover: song.cover, token });
            }
        }
        let path = song.path.clone();
        let sound = self.disk(move || match crate::tags::locked(&path) {
            // 轉出來會是雜音，不能給播放機
            Some(why) => Err(why.into()),
            None => crate::tags::sound(&path),
        }).await??;
        let ready = Arc::new(ready(&song, &sound, st, want, &accept, cap)?);
        let token = token(ready.end);
        if let Some(on) = lock(&self.on).as_mut() {
            if on.ready.len() > 4000 {
                on.ready.clear();
            }
            on.ready.insert(token.clone(), (id, ready.clone()));
        }
        Ok(Found { ready, cover: song.cover, token })
    }

    /// 一張封面；代號不對、不是封面的網址都沒有。
    async fn picture(&self, app: &App, path: &str) -> Option<Vec<u8>> {
        let (token, file) = path.strip_prefix('/')?.split_once('/')?;
        let hash = file.strip_suffix(".jpg").filter(|h| is_cover(h))?;
        let key = lock(&self.on).as_ref()?.key.clone();
        if !same(token, &token_of(&key, &format!("cover|{hash}"))) {
            return None;
        }
        let f = app.cover_file(hash);
        self.disk(move || std::fs::read(f)).await.ok()?.ok()
    }

    async fn answer(&self, app: &Ctx, path: &str, head: bool, headers: &HeaderMap) -> Reply {
        let gone = srv::not_found;
        let (token, file) = path.strip_prefix('/').and_then(|p| p.split_once('/')).filter(|(t, _)| t.len() == 32).ok_or_else(gone)?;
        let (stem, end) = file.rsplit_once('.').ok_or_else(gone)?;
        let (streams, known) = lock(&self.on).as_ref().map(|on| (on.streams.clone(), on.ready.get(token).cloned())).ok_or_else(gone)?;
        if is_cover(stem) && end == "jpg" {
            let data = self.picture(app, path).await.ok_or_else(gone)?;
            return Ok(([(header::CONTENT_TYPE, "image/jpeg")], data).into_response());
        }
        let id: i64 = stem.parse().map_err(|_| gone())?;
        // 認得的不必再查音樂庫：正在掃描、編號剛換過，播放機手上的網址也還能用
        let plan = match known {
            Some((n, r)) if r.end != end || n != id || !self.given(app, token, path) => return Err(gone()),
            Some((_, r)) => {
                let p = r.plan.path.clone();
                match self.disk(move || stamp(&p)).await {
                    Ok(Ok(st)) if st == r.stamp => r.plan.clone(),
                    Ok(Ok(_)) => return Err(gone()),
                    // 讀不到原檔，轉好的還在就照送
                    _ if r.plan.make.is_some() && streams.has(&r.plan) => r.plan.clone(),
                    Ok(Err(_)) => return Err(gone()),
                    Err(e) => return Err(srv::error(StatusCode::SERVICE_UNAVAILABLE, e)),
                }
            }
            None => {
                let f = self.find(app, id, Some(end)).await.map_err(|e| if e == STILL { srv::error(StatusCode::SERVICE_UNAVAILABLE, STILL) } else { gone() })?;
                if !same(token, &f.token) || !self.given(app, token, path) {
                    return Err(gone());
                }
                f.ready.plan.clone()
            }
        };
        stream::deliver(app, &streams, 0, plan, headers, Some(HELD), head).await
    }
}

const CLOSED: &str = "沒有選播放機";
const STILL: &str = "硬碟沒有回應";

fn base(at: SocketAddr) -> String {
    format!("http://{at}")
}

/// 32 個字，前四個只看得出是哪一把密鑰，見 `Feed::ours`。
fn token_of(key: &str, what: &str) -> String {
    mark(key) + &digest(&format!("{key}|{what}"))[..28]
}

fn mark(key: &str) -> String {
    digest(&format!("mark|{key}"))[..4].into()
}

fn digest(what: &str) -> String {
    use sha2::{Digest, Sha256};
    remote::hex(&Sha256::digest(what.as_bytes()))
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |x, (a, b)| x | (a ^ b)) == 0
}

fn is_cover(h: &str) -> bool {
    h.len() == 20 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

async fn key(app: &Arc<App>) -> Result<String> {
    let old = app.query(|db| Ok(lib::kv_get(db, "feed"))).await?;
    if let Some(k) = old.as_ref().and_then(|v| v["key"].as_str()).filter(|k| k.len() == 32) {
        return Ok(k.into());
    }
    // 正在掃描時寫入要排很久，不等它；還沒存到之前又開一次，也要用同一個
    let mut fresh = lock(&app.feed.fresh);
    if let Some(k) = fresh.as_ref() {
        return Ok(k.clone());
    }
    let new = remote::hex(&remote::random::<16>()?);
    let v = json!({"key": new});
    app.db.post(move |db| lib::kv_set(db, "feed", &v));
    *fresh = Some(new.clone());
    Ok(new)
}

fn song(db: &rusqlite::Connection, id: i64) -> Result<Option<Song>> {
    use rusqlite::OptionalExtension;
    let row = db.prepare_cached("SELECT t.path,t.dur,t.rate,t.bits,a.cover FROM tracks t LEFT JOIN albums a ON a.id=t.album_id WHERE t.id=?").and_then(|mut q| q.query_row([id], |r| {
        let n = |i: usize| r.get::<_, Option<i64>>(i).map(|n| n.and_then(|n| u32::try_from(n).ok()).unwrap_or(0));
        Ok((r.get::<_, String>(0)?, Song { path: PathBuf::new(), cut: None, dur: r.get::<_, Option<f64>>(1)?.unwrap_or(0.0), rate: n(2)?, bits: n(3)?, cover: r.get(4)? }))
    }).optional()).map_err(|e| e.to_string())?;
    let Some((path, mut s)) = row else { return Ok(None) };
    if crate::cue::is_part(&path) {
        // 音樂庫正在更新，查不到起訖時不能送出整個檔案
        let Some(c) = crate::cue::of(db, &path)? else { return Ok(None) };
        s.cut = Some(c);
    }
    s.path = PathBuf::from(crate::cue::real(&path));
    Ok(Some(s))
}

// ---------- 連線 ----------

type Lines = Arc<Mutex<Vec<Arc<Line>>>>;

struct Line {
    used: Mutex<Instant>,
    cut: watch::Sender<bool>,
}

fn serve(app: &Arc<App>, l: TcpListener, to: IpAddr, lines: Lines) -> watch::Sender<bool> {
    let (stop, mut stopped) = watch::channel(false);
    let router = axum::Router::new().fallback(answer).with_state(app.clone());
    let gate = Gate { l, to, lines, others: Arc::new(Semaphore::new(16)), app: Arc::downgrade(app) };
    tokio::spawn(async move {
        let end = async move { drop(stopped.wait_for(|s| *s).await) };
        let _ = axum::serve(gate, router).with_graceful_shutdown(end).await;
    });
    stop
}

async fn answer(State(app): State<Ctx>, method: Method, uri: Uri, headers: HeaderMap) -> Reply {
    app.feed.asked.fetch_add(1, SeqCst);
    if !matches!(method, Method::GET | Method::HEAD) {
        return Err(srv::not_found());
    }
    app.feed.answer(&app, uri.path(), method == Method::HEAD, &headers).await
}

/// 只讓那台播放機進來；同一個區域網路的其他裝置只拿得到封面。
struct Gate {
    l: TcpListener,
    to: IpAddr,
    lines: Lines,
    others: Arc<Semaphore>,
    app: Weak<App>,
}

impl axum::serve::Listener for Gate {
    type Io = Wire;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Wire, SocketAddr) {
        loop {
            let (s, peer) = axum::serve::Listener::accept(&mut self.l).await;
            if peer.ip().to_canonical() != self.to {
                if let Ok(turn) = self.others.clone().try_acquire_owned() {
                    let app = self.app.clone().upgrade().filter(|_| nearby(peer.ip().to_canonical()));
                    tokio::spawn(async move {
                        let _turn = turn;
                        let _ = tokio::time::timeout(Duration::from_secs(if app.is_some() { 10 } else { 2 }), refuse(s, app)).await;
                    });
                }
                continue;
            }
            let (cut, mut heard) = watch::channel(false);
            let line = Arc::new(Line { used: Mutex::new(Instant::now()), cut });
            let mut all = lock(&self.lines);
            // 播放機斷電時，舊的連線不會有人來關
            if all.len() >= LINES {
                if let Some(old) = all.iter().min_by_key(|l| *lock(&l.used)) {
                    old.cut.send_replace(true);
                }
            }
            all.push(line.clone());
            let gone: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move { drop(heard.wait_for(|x| *x).await) });
            return (Wire { s, line, gone: Some(gone), lines: self.lines.clone() }, peer);
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.l.local_addr()
    }
}

/// 家裡的網路才會用的位址。本機自己不算：這裡沒有要給它的東西。
fn nearby(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

/// 看不出這裡有什麼：不管問什麼都一樣。只有 `app` 在、又帶對封面代號的才給圖。
async fn refuse(mut s: TcpStream, app: Option<Arc<App>>) -> std::io::Result<()> {
    let (mut buf, mut n) = ([0; 4096], 0);
    // 附近的裝置可能分幾次送完
    while n < buf.len() {
        let got = tokio::time::timeout(Duration::from_secs(2), s.read(&mut buf[n..])).await??;
        n += got;
        if got == 0 || app.is_none() || buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let mut words = buf[..n].split(|b| *b == b' ');
    let (method, path) = (words.next().unwrap_or_default(), words.next().and_then(|p| std::str::from_utf8(p).ok()).unwrap_or_default());
    let image = match &app {
        Some(app) if matches!(method, b"GET" | b"HEAD") => app.feed.picture(app, path).await,
        _ => None,
    };
    let Some(image) = image else {
        s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
        return s.shutdown().await;
    };
    s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n", image.len()).as_bytes()).await?;
    if method == b"GET" {
        s.write_all(&image).await?;
    }
    s.shutdown().await
}

struct Wire {
    s: TcpStream,
    line: Arc<Line>,
    gone: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
    lines: Lines,
}

impl Wire {
    /// 被切斷了；對方沒在收資料、正卡著的時候也叫得醒。
    fn severed(&mut self, cx: &mut Context<'_>) -> bool {
        if self.gone.as_mut().is_some_and(|g| g.as_mut().poll(cx).is_ready()) {
            self.gone = None;
        }
        self.gone.is_none()
    }

    fn stir<T>(&self, r: Poll<T>) -> Poll<T> {
        if r.is_ready() {
            *lock(&self.line.used) = Instant::now();
        }
        r
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        lock(&self.lines).retain(|l| !Arc::ptr_eq(l, &self.line));
    }
}

impl AsyncRead for Wire {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if self.severed(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::ConnectionAborted.into()));
        }
        let r = Pin::new(&mut self.s).poll_read(cx, buf);
        self.stir(r)
    }
}

impl AsyncWrite for Wire {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        if self.severed(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::ConnectionAborted.into()));
        }
        let r = Pin::new(&mut self.s).poll_write(cx, buf);
        self.stir(r)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.s).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.s).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sound(codec: Codec, rate: u32, bits: u32, secs: u64) -> Sound {
        Sound { codec, rate, bits, channels: 2, frames: Some(u64::from(rate) * secs), ..Default::default() }
    }

    fn plan(s: &Sound, dur: f64, cut: Option<(f64, Option<f64>)>, accept: &[&str]) -> Result<(&'static str, bool, Option<u64>, u32, u32)> {
        let song = Song { path: "x".into(), cut, dur, rate: 0, bits: 0, cover: None };
        let accept: Vec<String> = accept.iter().flat_map(|a| listed(a)).collect();
        ready(&song, s, Stamp { len: 1000, at: 1 }, None, &accept, stream::CAP).map(|r| (r.end, r.sent.converted, r.plan.total, r.sent.rate, r.sent.bits))
    }

    #[test]
    fn originals_or_wav() {
        let of = |s: &Sound| plan(s, 10.0, None, &[]).unwrap();
        for (c, rate, end) in [(Codec::Flac, 768_000, "flac"), (Codec::Wav, 768_000, "wav"), (Codec::Alac, 384_000, "m4a"), (Codec::Aiff, 44100, "aiff"), (Codec::Mp3, 44100, "mp3"), (Codec::Dsf, 22_579_200, "dsf"), (Codec::Dff, 24_576_000, "dff")] {
            assert_eq!(of(&sound(c, rate, 24, 10)), (end, false, Some(1000), rate, if c == Codec::Mp3 { 0 } else { 24 }), "{c:?}");
        }
        for c in [Codec::Ape, Codec::WavPack, Codec::Aac, Codec::Vorbis, Codec::Opus, Codec::Other] {
            assert_eq!(of(&sound(c, 44100, 24, 10)), ("wav", true, Some(44 + 441_000 * 6), 44100, 24), "{c:?}");
        }
        // DST 壓縮的 DFF、超過 DSD512 的
        let dst = Sound { packed: true, dsd: true, frames: None, ..sound(Codec::Dff, 2_822_400, 1, 10) };
        assert_eq!(of(&dst), ("wav", true, None, 176_400, 24));
        assert_eq!(of(&Sound { dsd: true, ..sound(Codec::Dsf, 45_158_400, 1, 10) }), ("wav", true, Some(44 + 1_764_000 * 6), 176_400, 24));
        for odd in [Sound { float: true, ..sound(Codec::Wav, 48000, 32, 10) }, Sound { swapped: true, ..sound(Codec::Aiff, 48000, 16, 10) }, Sound { channels: 6, ..sound(Codec::Flac, 48000, 16, 10) }, sound(Codec::Flac, 1_000_000, 16, 10)] {
            assert!(of(&odd).1, "{odd:?}");
        }
        // 認不出來又沒有取樣率
        assert_eq!(of(&Sound::default()).3, 44100);
    }

    /// 後來加的六種：播放機都不認得，換成 WAV。無損的照來源，有損的 24 位元、兩聲道。
    #[test]
    fn newer_formats_become_wav() {
        for c in [Codec::Tak, Codec::Tta, Codec::WmaLossless, Codec::MkaLossless] {
            for (rate, bits, channels, want) in [(44100, 16, 2, (16, 2, true)), (192_000, 24, 2, (24, 2, true)), (96000, 20, 2, (24, 2, true)), (22050, 8, 1, (16, 1, true)), (48000, 24, 6, (24, 2, false))] {
                let s = Sound { channels, ..sound(c, rate, bits, 10) };
                let w = wave(&s, None);
                assert!(!whole(&s) && mime(c, &["audio/*".into()]).is_none(), "{c:?} 不能原樣送");
                assert_eq!((w.rate, (w.bits, w.channels, w.exact), w.frames), (rate, want, s.frames), "{c:?} {s:?}");
                // 外殼的時間記得不夠細的，要從頭解碼再數過去
                assert_eq!(w.jump, matches!(c, Codec::Tak | Codec::Tta), "{c:?}");
            }
        }
        for c in [Codec::Wma, Codec::Musepack, Codec::Aac, Codec::Mka] {
            let w = wave(&Sound { frames: None, ..sound(c, 44100, 0, 10) }, None);
            assert_eq!((w.rate, w.bits, w.channels, w.frames, w.jump, w.exact), (44100, 24, 2, None, false, false), "{c:?}");
        }
        // AAC 藏著另一半的取樣率與聲道，裝在 MKA 裡的也一樣；語音的 WMA 是真的單聲道
        let low = |c| { let w = wave(&Sound { channels: 1, frames: None, ..sound(c, 16000, 0, 10) }, None); (w.rate, w.channels) };
        assert_eq!((low(Codec::Aac), low(Codec::Mka), low(Codec::Wma)), ((32000, 2), (32000, 2), (16000, 1)));
        // Musepack 每一段都往後挪同樣多，長度不變
        let cut = |c, a, b| { let w = wave(&sound(c, 44100, 0, 10), Some((a, b))); (w.first, w.frames) };
        assert_eq!((cut(Codec::Musepack, 0.0, Some(4.0)), cut(Codec::Musepack, 4.0, None)), ((481, Some(4 * 44100)), (4 * 44100 + 481, Some(6 * 44100))));
    }

    #[test]
    fn long_songs() {
        // 32 位元 768 kHz 十分鐘就超過，換成 MP3；太長的連 MP3 都放不下
        let s = sound(Codec::WavPack, 768_000, 32, 600);
        assert_eq!(plan(&s, 600.0, None, &[]).unwrap(), ("mp3", true, Some(Make::Mp3(320).total(600.0)), 48000, 0));
        assert_eq!(plan(&sound(Codec::Ape, 96000, 24, 3600), 3600.0, None, &[]).unwrap().0, "wav", "一小時的 24/96 還是 WAV");
        assert!(plan(&sound(Codec::Ape, 44100, 16, 400_000), 4e5, None, &[]).is_err());
        // 原檔直送沒有這個限制
        assert_eq!(plan(&sound(Codec::Flac, 768_000, 24, 40_000), 4e4, None, &[]).unwrap().0, "flac");
    }

    /// 每個交界兩邊算出來的是同一個取樣，除不盡的取樣率也是。
    #[test]
    fn joints() {
        for rate in [8000, 11025, 32000, 44100, 48000, 88200, 96000, 192_000, 352_800, 768_000] {
            let s = sound(Codec::Flac, rate, 16, 600);
            let marks: Vec<f64> = (0..200u32).map(|i| f64::from(i * 211 % 75 + i * 225) / 75.0).collect();
            let mut next = 0;
            for (i, a) in marks.iter().enumerate() {
                let w = wave(&s, Some((*a, marks.get(i + 1).copied())));
                assert_eq!(w.first, next, "{rate} {i}");
                next = w.first + w.frames.unwrap();
            }
            assert_eq!(next, u64::from(rate) * 600, "最後一首到檔案結束");
        }
        // CUE 寫得比檔案長：到檔案結束就好
        let w = wave(&sound(Codec::Flac, 44100, 16, 10), Some((9.0, Some(12.0))));
        assert_eq!((w.first, w.frames), (9 * 44100, Some(44100)));
    }

    #[test]
    fn what_the_player_lists() {
        let f = sound(Codec::Flac, 44100, 16, 10);
        for (list, raw) in [(&[][..], true), (&["audio/flac"], true), (&["http-get:*:audio/x-flac:DLNA.ORG_PN=FLAC;DLNA.ORG_OP=01"], true), (&["AUDIO/FLAC; rate=44100"], true), (&["audio/*"], true),
                            (&["http-get:*:*:*"], true), (&["audio/wav,audio/mpeg"], false), (&["audio/flacx"], false)] {
            assert_eq!(!plan(&f, 10.0, None, list).unwrap().1, raw, "{list:?}");
        }
    }

    /// 封面給家裡的網路；外面的、本機的都不給。
    #[test]
    fn who_is_nearby() {
        for (ip, want) in [("192.168.1.20", true), ("10.0.0.3", true), ("172.16.5.5", true), ("169.254.7.7", true), ("fe80::1", true), ("fd00::5", true), ("127.0.0.1", false), ("172.32.0.1", false), ("100.90.1.2", false), ("8.8.8.8", false), ("2001:db8::1", false), ("::1", false)] {
            assert_eq!(nearby(ip.parse().unwrap()), want, "{ip}");
        }
    }

    /// 沒有回應的硬碟不會把要求卡住，也不會一直多開執行緒。
    #[tokio::test]
    async fn a_dead_disk_does_not_hang() {
        let began = Instant::now();
        let r = stream::in_time(Some(Duration::from_millis(50)), || std::thread::sleep(Duration::from_millis(600))).await;
        assert!(r.is_err() && began.elapsed() < Duration::from_millis(500));
    }
}
