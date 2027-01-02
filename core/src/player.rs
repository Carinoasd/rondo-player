//! 播放核心：用具名管道控制 mpv。
//!
//! 濾鏡（音量平衡、等化器）跟著每一首歌載入，換曲時剛好在接點切換；mpv 本身的濾鏡設定一直是空的。
//! mpv 的播放清單只放「現在這首」和「下一首」，讓它能無縫銜接；完整佇列由這裡管理。
use crate::leap::Leap;
use crate::loudness::{Around, Level};
use crate::text::round2;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

/// 播到網路播放機的那一半。要用到這裡的狀態，所以掛在底下；檔案是 `far.rs`
#[path = "far.rs"]
pub mod far;

/// 音樂檔會用到的解碼器。m4a、aiff、wav 裡可以放任何編碼，不限制的話，改過副檔名的檔案能叫出 FFmpeg 裡少人用、弱點多的解碼器。
macro_rules! codecs {
    () => {
        "codec_whitelist=[flac,alac,aac,mp3float,mp3,mp2float,mp2,mp1float,mp1,vorbis,opus,libopus,ape,wavpack,ac3,eac3,dca,\
dst,dsd_lsbf,dsd_msbf,dsd_lsbf_planar,dsd_msbf_planar,pcm_u8,pcm_s8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,\
pcm_f32le,pcm_f32be,pcm_f64le,pcm_f64be,pcm_alaw,pcm_mulaw,adpcm_ms,adpcm_ima_wav,adpcm_ima_qt]"
    };
}
/// 只當音檔開啟：偽裝成音檔的播放清單不會被解析，也不會連網或去開網路芳鄰上的檔案。
pub const SAFE_OPEN: [&str; 4] = [
    "--access-references=no",
    "--demuxer=lavf",
    concat!("--demuxer-lavf-o=protocol_whitelist=[file],format_whitelist=[flac,wav,w64,dsf,iff,mov,mp3,ogg,aiff,ape,wv],", codecs!()),
    concat!("--ad-lavc-o=", codecs!()),
];

/// 後來加的六種才放寬，跟著每一首歌給。不能加進上面那份：有版權鎖的 WMA 改名成 `.mp3`，讀標籤時看不出來，
/// 播放核心卻認得，會放出滿格的雜音。
fn wider(ext: &str) -> Option<[(&'static str, String); 2]> {
    crate::tags::newer(ext).then(|| {
        let add = |s: &str| {
            let s = s.split_once("-o=").map_or(s, |x| x.1);
            s.replace("format_whitelist=[", "format_whitelist=[tak,tta,asf,mpc,mpc8,aac,matroska,").replace("codec_whitelist=[", "codec_whitelist=[tak,tta,mpc7,mpc8,wmav1,wmav2,wmapro,wmalossless,wmavoice,truehd,mlp,")
        };
        [("demuxer-lavf-o", add(SAFE_OPEN[2])), ("ad-lavc-o", add(SAFE_OPEN[3]))]
    })
}

/// 只跑一次的 mpv 開這種檔案時的參數；原本的格式就是上面四個。
pub fn safe_open(ext: &str) -> Vec<String> {
    let mut a = SAFE_OPEN.map(String::from).to_vec();
    if let Some(w) = wider(ext) {
        a.truncate(2);
        a.extend(w.map(|(k, v)| format!("--{k}={v}")));
    }
    a
}
/// 需要重新取樣時（Windows 混音器和檔案的取樣率不同、裝置不支援）用的濾波器。
/// mpv 預設的長度 16 在 44.1 換 48 kHz 時，20 kHz 會少 9 dB；這樣是 0 dB，十分鐘的音樂多用 0.2 秒 CPU。
/// 不必重新取樣時完全沒有作用。會改變聲音，所以預設關閉。
pub const RESAMPLE: [(&str, &str, &str); 2] = [("audio-swresample-o", "filter_size=64", ""), ("audio-resample-cutoff", "0.95", "0")];
/// mpv 會把 DSD 轉成 PCM；轉到多數 DAC 都支援的 44.1k 倍數。
pub(crate) const DSD_RATE: &str = "176400";
/// 剛開機、防毒軟體在檢查時，mpv 可能很久才準備好。還活著就等，自己結束了才算失敗。
const BOOT: Duration = Duration::from_secs(60);
/// 開程式後這麼久以內 mpv 就壞掉，當作開不起來。
const SOON: Duration = Duration::from_secs(5);
/// 獨占時暫停多久就把裝置讓出來。
const REST: Duration = Duration::from_secs(10);
/// 獨占時聽得到的最小音量：再小，mpv 換成 256 格之後就是 0。
const FAINT: f64 = 13.0;
/// mpv 屬性，以及實際狀態裡的名稱；沒有名稱的另外處理。
const WATCH: [(&str, &str); 13] = [("time-pos", ""), ("duration", ""), ("pause", ""), ("idle-active", ""), ("audio-params", "in"), ("audio-out-params", "out"), ("current-ao", "ao"),
    ("current-tracks/audio", "track"), ("volume", "volume"), ("mute", "mute"), ("audio-exclusive", "exclusive"), ("audio-device", "device"), ("audio-device-list", "")];

/// 等 mpv 回應，最多等兩次。
const PATIENCE: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });

pub type Result<T> = std::result::Result<T, String>;

// ---------- 找 mpv ----------

/// 依序找：環境變數 RONDO_MPV、主程式旁邊、C:\tools\mpv、PATH。
pub fn find_mpv() -> Option<PathBuf> {
    let mut first: Vec<PathBuf> = std::env::var_os("RONDO_MPV").map(PathBuf::from).into_iter().collect();
    if let Some(dir) = std::env::current_exe().ok().as_deref().and_then(Path::parent) {
        first.extend([dir.join("mpv").join(EXE), dir.join(EXE)]);
    }
    first.push(PathBuf::from(r"C:\tools\mpv\mpv.exe"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    find_in(&first, std::env::split_paths(&path), std::env::current_dir().ok().as_deref())
}

const EXE: &str = if cfg!(windows) { "mpv.exe" } else { "mpv" };

/// 只接受絕對路徑，也不從目前資料夾找，免得執行到別人放在那裡的 mpv。
pub fn find_in(first: &[PathBuf], path: impl Iterator<Item = PathBuf>, cwd: Option<&Path>) -> Option<PathBuf> {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let here = cwd.and_then(real);
    let dirs = path.filter(|d| d.is_absolute() && (here.is_none() || real(d) != here)).map(|d| d.join(EXE));
    first.iter().cloned().chain(dirs).find(|p| p.is_absolute() && p.is_file())
}

// ---------- mpv 行程 ----------

/// 主程式不論怎麼結束，mpv 都會跟著結束。
#[cfg(windows)]
struct Job(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: 這是核心物件的代號，可以在任何執行緒使用與關閉
unsafe impl Send for Job {}

#[cfg(windows)]
impl Job {
    fn hold(child: &Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::*;
        // SAFETY: 參數都是有效的指標與大小；失敗時只是少一層保險
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const info).cast(), size_of_val(&info) as u32);
            AssignProcessToJobObject(job, child.as_raw_handle());
            Some(Self(job))
        }
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: 代號由 CreateJobObjectW 取得，只關閉一次
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

pub(crate) struct Mpv {
    child: Child,
    #[cfg(windows)]
    _job: Option<Job>,
    /// 主程式不論怎麼結束，這條線都會斷，mpv 就跟著結束。
    #[cfg(unix)]
    line: Option<std::os::unix::net::UnixStream>,
}

impl Mpv {
    #[cfg(unix)]
    fn spawn(exe: &Path, args: &[String]) -> std::io::Result<Self> {
        let (mut mine, theirs) = std::os::unix::net::UnixStream::pair()?;
        // 這條線沒有人讀，事件不要送來，不然會塞滿
        std::io::Write::write_all(&mut mine, b"{\"command\":[\"disable_event\",\"all\"]}\n")?;
        let args = [args, &["--input-ipc-client=fd://0".to_string()]].concat();
        let mut me = Self::run(exe, &args, std::os::fd::OwnedFd::from(theirs).into(), Stdio::null(), 0, None)?;
        me.line = Some(mine);
        Ok(me)
    }

    #[cfg(not(unix))]
    fn spawn(exe: &Path, args: &[String]) -> std::io::Result<Self> {
        Self::run(exe, args, Stdio::null(), Stdio::null(), 0, None)
    }

    /// 在指定的資料夾裡執行，做完就結束。
    pub(crate) fn within(exe: &Path, args: &[String], dir: &Path) -> std::io::Result<Self> {
        Self::run(exe, &no_media(args), Stdio::null(), Stdio::null(), 0, Some(dir))
    }

    /// 轉檔用：從標準輸出拿結果。優先順序較低，不會搶走播放需要的時間。
    pub(crate) fn pipe(exe: &Path, args: &[String]) -> std::io::Result<(Self, ChildStdout)> {
        let mut me = Self::run(exe, &no_media(args), Stdio::null(), Stdio::piped(), 0x4000, None)?; // BELOW_NORMAL_PRIORITY_CLASS
        let out = me.child.stdout.take().ok_or_else(|| std::io::Error::other("沒有輸出"))?;
        Ok((me, out))
    }

    /// 背景解碼用：優先權最低，不和其他程式搶。
    pub(crate) fn decode(exe: &Path, args: &[String]) -> std::io::Result<(Self, Option<ChildStdout>)> {
        let mut me = Self::run(exe, &no_media(args), Stdio::null(), if cfg!(windows) { Stdio::null() } else { Stdio::piped() }, 0x40, None)?; // IDLE_PRIORITY_CLASS
        let out = me.child.stdout.take();
        Ok((me, out))
    }

    /// `flags` 是 Windows 的優先順序，Mac 換成差不多的；Linux 不用。
    fn run(exe: &Path, args: &[String], input: Stdio, out: Stdio, flags: u32, dir: Option<&Path>) -> std::io::Result<Self> {
        let mut c = Command::new(exe);
        c.args(args).stdin(input).stdout(out).stderr(Stdio::null());
        if let Some(d) = dir {
            c.current_dir(d);
        }
        // SACD 從這台電腦自己的位址讀，不能繞到代理伺服器去
        for k in ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"] {
            c.env_remove(k);
        }
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000 | flags); // CREATE_NO_WINDOW
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = flags;
        let child = c.spawn()?;
        #[cfg(target_os = "macos")]
        if flags != 0 {
            // SAFETY: 只改剛開的這個子程序；失敗時只是沒有降低
            unsafe { libc::setpriority(libc::PRIO_PROCESS, child.id(), if flags == 0x40 { 15 } else { 5 }) };
        }
        Ok(Self {
            #[cfg(windows)]
            _job: Job::hold(&child),
            #[cfg(unix)]
            line: None,
            child,
        })
    }

    /// 沒有回應時直接結束；連線斷掉後會走當掉的那條路。
    fn kill(&mut self) {
        let _ = self.child.kill();
    }

    /// 已經結束，而且不是正常結束。
    pub(crate) fn failed(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(s)) if !s.success())
    }

    pub(crate) fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        if !self.ended() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// 新版 mpv 會自己向 Windows 登記媒體控制，和 Rondo 的重複；舊版不認得這個參數。
const NO_MEDIA: &str = "--media-controls=no";
static OLD_MPV: AtomicBool = AtomicBool::new(false);

/// 沒有這個參數時，打不開檔案的 mpv 在 Windows 上可能永遠不會結束。
/// 一定要在最前面：`args` 的最後是 `--` 和檔名，放後面會被當成另一個檔案。
fn no_media(args: &[String]) -> Vec<String> {
    (cfg!(windows) && media_controls()).then(|| NO_MEDIA.to_string()).into_iter().chain(args.iter().cloned()).collect()
}

fn media_controls() -> bool {
    !OLD_MPV.load(Ordering::SeqCst)
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

fn pipe_name() -> String {
    let id = format!("rondo-{}-{:016x}", std::process::id(), fastrand::u64(..));
    if cfg!(windows) { format!(r"\\.\pipe\{id}") } else { std::env::temp_dir().join(id + ".sock").to_string_lossy().into_owned() }
}

async fn open_pipe(name: &str) -> std::io::Result<Box<dyn Stream>> {
    #[cfg(windows)]
    return Ok(Box::new(tokio::net::windows::named_pipe::ClientOptions::new().open(name)?));
    #[cfg(unix)]
    {
        let s = tokio::net::UnixStream::connect(name).await?;
        let _ = std::fs::remove_file(name);
        Ok(Box::new(s))
    }
}

// ---------- 播放器 ----------

/// 檔案剛開始播就關掉無縫銜接，mpv 會清掉前一首還沒播出來的聲音；過了這麼多秒才設定。
const SETTLED: f64 = 0.2;

pub type Cut = (f64, Option<f64>);

/// 播放器需要外面提供的東西。這些函式不可等待播放器本身。
pub trait Host: Send + Sync + 'static {
    /// 歌曲編號 -> 檔案路徑、副檔名
    fn lookup(&self, id: i64) -> Result<(String, String)>;
    /// 只播檔案的一段時：起點與終點（秒）。沒有終點就播到檔案結束
    fn cut(&self, _id: i64) -> Result<Option<Cut>> {
        Ok(None)
    }
    /// mpv 說的長度不準的，這首實際多長：`.aac` 用開頭的位元率猜，可以差十幾倍；Musepack 少掉最後一格；沒寫長度的 MKA 一開始只有兩秒，邊播邊長
    fn length(&self, _id: i64) -> Option<f64> {
        None
    }
    /// 後來加的格式：音樂庫記著這個檔案不能播的理由，見 `tags::REASONS`。不能去讀檔案：硬碟在睡的時候，按下去不能沒有反應
    fn barred(&self, _path: &str) -> Option<&'static str> {
        None
    }
    /// 狀態有變；參數為真時佇列也變了
    fn changed(&self, queue: bool);
    /// 算一次播放
    fn played(&self, id: i64);
    /// 這首歌的音量平衡；關閉時沒有。`last` 是正在播的那一首用的，只有接著播時才給
    fn level(&self, _at: Around, _last: Option<&Level>) -> Option<Level> {
        None
    }
    /// 這個輸出裝置與這首歌要套用的濾鏡；沒有就完全不加。等化器還會再加大聲時，會記進 `level`
    fn filter(&self, _device: &str, _id: Option<i64>, _level: Option<&mut Level>) -> Option<String> {
        None
    }
    /// 這個檔案在哪一個音樂資料夾裡；不知道的話，讀不到時就照平常的方式跳過
    fn root(&self, _path: &str) -> Option<PathBuf> {
        None
    }
    /// 播到一半斷了：裝置不見、停住不動或 mpv 當掉
    fn broke(&self) {}
    /// 這首歌屬於哪一張專輯
    fn album(&self, _id: i64) -> Option<i64> {
        None
    }
    /// 這首上次記進播放紀錄是幾秒前；認回播放機正在播的清單時用，才不會多記或少記
    fn heard(&self, _id: i64) -> Option<f64> {
        None
    }
    /// 給網路播放機的音檔從哪裡來；沒有就不能選播放機
    fn source(&self) -> Option<Arc<dyn far::Source>> {
        None
    }
}

/// 輸出裝置出問題或 mpv 當掉後，隔幾秒再試一次；都不行就停在原地等使用者。
const RETRY: [u64; 5] = [1, 2, 4, 8, 15];
/// 整個音樂資料夾連不上：停在原位，連回來再接著播。
pub(crate) const AWAY: &str = "音樂資料夾連不上，連回來會接著播";
/// 等資料夾回來：隔幾秒看一次、最多看幾次。太久才回來的不自己出聲。
const LOOK: (Duration, u32) = (Duration::from_secs(if cfg!(test) { 1 } else { 3 }), 200);
/// 看一個資料夾最多等多久；網路上的斷線時可能要二十幾秒才知道。
const REACH: Duration = Duration::from_secs(30);
/// 離結尾還有這麼多秒就說播完了，可能是讀到一半斷線：播放核心分不出來。
const SHORT: f64 = 10.0;
/// 應該在播，位置卻這麼多秒沒有前進，就重開輸出。電腦睡醒後有些驅動程式會這樣。
const STALL: u32 = 6;
/// 等檔案開始播，超過這麼多秒就告訴使用者。不自己跳過：硬碟醒得慢時，會一路跳完整個佇列。
const SLOW: u32 = 12;
/// mpv 打不開輸出裝置時的說法。它會當成這首歌壞了，接著試下一首。
const NO_OUTPUT: &str = "audio output initialization failed";

/// mpv 認不出格式時的說法。
const ODD: &str = "unrecognized file format";

/// mpv 這樣說的，可能只是聲音前面有標籤。封面很大時它會猜成 MP3，TAK 則是認得卻解不開，兩種都說裡面沒有聲音。
const LOST: [&str; 2] = [ODD, SILENT];
const SILENT: &str = "no audio or video data played";
pub(crate) const UNKNOWN: &str = "不支援這種檔案";

/// 一定打不開的檔名。
const NOWHERE: &str = if cfg!(windows) { r"\\.\rondo-nowhere" } else { "/dev/null/rondo" };

/// 要跳到檔案的第 `at` 秒時，先跳到多少秒之前，再把多的丟掉。只有直接跳不準的格式才需要，量到的數字在 `docs/FORMATS.md`。
/// Musepack 的索引前面幾筆是錯的，而且會跳到後面那一格，少掉最多兩秒；WMA 會晚到四分之一秒；AAC 的第一格要有前一格才解得對。
fn ahead(ext: &str, at: f64) -> Option<f64> {
    match ext {
        "mpc" if at < 12.0 => Some(at.max(0.0)),
        "mpc" => Some(3.0),
        "wma" => Some(0.5),
        "aac" => Some(0.1),
        _ => None,
    }
}

/// 沒有索引的格式要從頭讀到跳過去的地方。一次多讀一些，網路上的檔案快四成。
pub(crate) fn sought(ext: &str) -> bool {
    matches!(ext, "tak" | "aac" | "mpc")
}

/// 只跑一次的 mpv 從第 `at` 秒開始時，要多給的參數。
pub(crate) fn seek_args(ext: &str, at: f64) -> Vec<String> {
    let mut a: Vec<String> = ahead(ext, at).map(|t| format!("--hr-seek-demuxer-offset={t:.3}")).into_iter().collect();
    a.extend(sought(ext).then(|| format!("--stream-buffer-size={BIG}")));
    a
}

const BIG: &str = "1MiB";

/// TAK 往後拉不到這麼多就照平常的方式讀過去，再多才換替身。
const NEARBY: f64 = 8e6;

/// 找 TAK 的位置要讀檔案：最多先等這麼久，還沒好就先讓正在響的停下來。
const MOMENT: Duration = Duration::from_millis(300);

/// 換歌時看一眼檔案的開頭，最多等這麼久；讀不到就照音樂庫記的。
const GLANCE: Duration = Duration::from_millis(100);

/// 因為輸出裝置或 mpv 停住的地方。
#[derive(Clone, Copy, Debug)]
struct Hold {
    n: i64,
    id: i64,
    pos: f64,
    counted: bool,
    /// 會自己再試
    auto: bool,
}

/// 睡眠定時。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sleep {
    At(Instant),
    /// 播完目前這首
    Track,
    /// 播完目前這張，也就是佇列裡接著的同一張專輯
    Album,
}

struct Link {
    gen: u64,
    write: mpsc::UnboundedSender<String>,
}

struct State {
    queue: Vec<i64>,
    index: i64,
    repeat: String,
    volume: f64,
    device: String,
    exclusive: bool,
    /// 重新取樣用比較長的濾波器
    fine: bool,
    pos: f64,
    dur: f64,
    full: f64, // 整個檔案的長度
    known: Option<f64>, // 這首的長度，有的話不看上面那個
    cut: Cut,  // 正在播的是檔案的哪一段
    cuts: HashMap<i64, Cut>, // mpv 的項目編號 -> 哪一段
    paused: bool,
    idle: bool,
    rest: bool, // mpv 最後說的 idle；很快停下、開始又停下時，它不會再說一次
    out: Map<String, Value>,
    error: Option<String>,
    told: Option<Instant>, // 上面那句是解不開的理由時，什麼時候說的
    link: Option<Link>,
    gen: u64,
    req: i64,
    wait: HashMap<i64, oneshot::Sender<Value>>,
    entry: HashMap<i64, i64>, // mpv 的項目編號 -> 佇列位置
    outdated: HashSet<i64>,   // 已經載入，但佇列改過，輪到時不該播的項目
    next: Option<i64>,        // 已預載的下一首
    tail: (Option<f64>, bool), // mpv 正在播的檔案播到哪裡（None 是檔案結尾）、播完要不要等聲音出完
    drain: bool,               // 播一小段之後才告訴 mpv 要等聲音出完
    flow: Option<(i64, Cut, Made)>, // 下一首就在同一個檔案接著播，不另外載入：歌曲編號、哪一段、濾鏡（和現在的相同）
    run: bool,                 // mpv 正在播一個檔案
    early: Option<i64>,       // 比 loadfile 回覆更早到的 start-file
    ended_early: Option<Value>, // 上面那個還沒等到回覆就結束了
    counted: bool,
    fails: u32,
    live: bool,     // 佇列正在進行
    finished: bool, // 佇列已自然播完
    ended: Option<Instant>, // 什麼時候播完的
    filter: String, // 這首歌的濾鏡，平常是空的
    level: Option<Level>,
    broken: bool, // mpv 說濾鏡失效了，聲音沒有經過處理
    on: Option<i64>, // 正在播的 mpv 項目
    made: HashMap<i64, Made>, // mpv 的項目編號 -> 載入時給的濾鏡
    leaps: HashMap<i64, Leap>, // mpv 的項目編號 -> TAK 從中間開始的替身
    spare: Option<(String, f64, Leap)>, // 拉進度時先做好的替身：檔案、從第幾秒
    plain: HashSet<String>, // 用替身打不開的檔案，之後都從頭讀
    fronts: HashMap<String, u64>, // mpv 放不出來的檔案，聲音從第幾個位元組開始
    tried: HashSet<i64>, // 放不出來、已經看過前面有沒有標籤的歌
    heard: (f64, f64), // 正在播的檔案從第幾秒到第幾秒是讀過的
    turn: u64, // 換了幾次歌：使用者的、自己接著播的不算
    resume: Option<(i64, f64, bool)>, // 更新前播的歌、位置、算過播放次數沒有
    devices: Value,
    hold: Option<Hold>,
    holds: i64,
    /// 正在看是不是整個資料夾斷線
    checking: bool,
    tries: u32,  // 連續自動再試了幾次
    base: (f64, bool), // 這首歌從哪裡開始播、開始前算過播放次數沒有
    closing: bool,
    sleep: Option<Sleep>,
    same: Option<(i64, i64)>, // 確定同一張專輯的前後兩首
    asked: Option<(i64, i64)>, // 上一次問的是哪兩首
    unsure: bool, // 播完這張就停，但還不知道下一首是不是同一張
    still: Option<Instant>, // 獨占時從什麼時候開始暫停
    slow: bool, // 等了很久還讀不到
    hushed: bool, // 自己讓前一首先停下來、還沒載入下一首，不是閒著
    finding: usize, // 正在找 TAK 的位置
    skipped: u32, // 連續跳過幾首解不開的
    why: Option<&'static str>, // 跳過的理由，換到能播的或停下來才說，不要跳一首說一次
    freed: bool, // 暫停太久，先把裝置讓給別的程式
    far: Option<Box<far::Far>>, // 選了網路播放機。`device` 還是電腦上的那個，mpv 只認它
}

/// 一首歌載入 mpv 時決定的處理。
#[derive(Clone, Debug, Default, PartialEq)]
struct Made {
    filter: String,
    level: Option<Level>,
    /// 從哪裡開始播、這次播放算過了沒
    from: (f64, bool),
    /// 不用 mpv 說的長度，見 `Host::length`
    length: Option<f64>,
    /// 解不開的理由；這種沒有交給 mpv
    locked: Option<&'static str>,
    /// 從檔案的第幾個位元組開始，見 `State::fronts`
    front: u64,
}

/// 某一刻的佇列，復原與切換時用。
#[derive(Clone, Debug)]
pub struct Shot {
    pub ids: Vec<i64>,
    pub index: i64,
    pub pos: f64,
    dur: f64,
    live: bool,
    paused: bool,
    counted: bool,
    /// 現在暫停著就放回去，不出聲；切換到另一份佇列是要聽它，不管這個
    hush: bool,
    /// 那時已經播完了
    over: bool,
}

impl Shot {
    /// 要從 `index` 的 `pos` 秒開始播的佇列；`counted` 是這一首算過播放次數沒有。
    pub fn new(ids: Vec<i64>, index: i64, pos: f64, counted: bool) -> Self {
        Self { ids, index, pos, dur: 0.0, live: true, paused: false, counted, hush: false, over: false }
    }

    /// 停在一首歌的中間，而且還沒算過播放次數。
    pub fn fresh(&self) -> bool {
        self.pos > 0.0 && !self.counted
    }

    /// 只留還在音樂庫裡的；停下來的那首不在時，從它後面那首的開頭播。
    pub fn keep(&mut self, alive: &HashSet<i64>) {
        let at = usize::try_from(self.index).unwrap_or(0);
        if self.ids.get(at).is_some_and(|i| !alive.contains(i)) {
            (self.pos, self.counted) = (0.0, false);
        }
        let before = self.ids.iter().take(at).filter(|i| alive.contains(i)).count() as i64;
        self.ids.retain(|i| alive.contains(i));
        if self.index >= 0 {
            self.index = before.min(self.ids.len() as i64 - 1);
        }
    }
}

/// 第幾次換歌、佇列的第幾首、歌曲編號、從哪裡開始與算過播放次數沒有。
type Spot = (u64, i64, i64, (f64, bool));

/// 放開狀態鎖之後才做的事。
#[derive(Default)]
struct After {
    played: Option<i64>,
    changed: Option<bool>,
    preload: bool,
    held: Option<i64>,
    /// 替身打不開：第幾次換歌、哪一首、從哪裡
    again: Option<Spot>,
    /// 讀不到，或還沒播到結尾就說播完了：可能是整個資料夾斷線
    cut: Option<Cutoff>,
    /// 放不出來，可能只是前面有標籤：同上，以及這次從第幾個位元組開始、mpv 怎麼說
    odd: Option<(Spot, u64, &'static str)>,
}

/// 斷在哪一首的哪裡。
#[derive(Clone, Copy)]
struct Cutoff {
    spot: Spot,
    dur: f64,
    /// 當成播完了、還沒記下的那一次播放：確定不是斷線才記
    owed: Option<i64>,
}

/// 資料夾現在是不是連不上。打得開卻是空的，多半是磁碟還沒掛好。
async fn away(root: PathBuf) -> bool {
    let look = tokio::task::spawn_blocking(move || std::fs::read_dir(crate::library::long(&root.to_string_lossy())).is_ok_and(|mut d| d.next().is_some_and(|x| x.is_ok())));
    !matches!(timeout(REACH, look).await, Ok(Ok(true)))
}

/// mpv 的錯誤換成看得懂的話；沒列到的照原樣。
fn say(e: &str) -> &str {
    match e {
        "loading failed" => "檔案讀不到",
        ODD => UNKNOWN,
        SILENT => "檔案裡沒有聲音",
        _ => e,
    }
}

impl State {
    /// 獨占輸出多半是整數格式，mpv 的音量只分 256 格，太小會變成完全沒聲音；停在聽得到的最小一格。
    fn level_for_mpv(&self) -> f64 {
        if self.exclusive && self.volume > 0.0 { self.volume.max(FAINT) } else { self.volume }
    }

    fn len(&self) -> i64 {
        self.queue.len() as i64
    }

    fn current(&self) -> Option<i64> {
        self.queue.get(usize::try_from(self.index).ok()?).copied()
    }

    /// 現在這首和佇列的下一首。
    fn pair(&self) -> Option<(i64, i64)> {
        self.current().zip(self.queue.get(usize::try_from(self.index + 1).ok()?).copied())
    }

    fn following(&self) -> Option<i64> {
        match self.repeat.as_str() {
            _ if self.queue.is_empty() || self.sleep == Some(Sleep::Track) => None,
            _ if self.sleep == Some(Sleep::Album) => {
                let pair = self.pair();
                (pair.is_some() && pair == self.same && self.repeat != "one").then_some(self.index + 1)
            }
            "one" => Some(self.index),
            _ if self.index + 1 < self.len() => Some(self.index + 1),
            "all" => Some(0),
            _ => None,
        }
    }

    /// `i` 前後各是哪一首。單曲循環時不算整張連播。
    fn around(&self, i: i64) -> Option<Around> {
        let at = |i: i64| usize::try_from(i).ok().and_then(|i| self.queue.get(i).copied());
        let near = |i: i64| at(i).filter(|_| self.repeat != "one");
        Some(Around { prev: near(i - 1), id: at(i)?, next: near(i + 1) })
    }

    fn started(&mut self, i: i64, entry: i64, after: &mut After) {
        self.on = Some(entry);
        // 停下又馬上接著播時，mpv 不一定會說中間停過
        self.idle = false;
        self.broken = false;
        self.made.retain(|e, _| *e >= entry);
        self.leaps.retain(|e, _| *e >= entry);
        self.outdated.retain(|e| *e > entry);
        let mut from = (0.0, false);
        if self.made.get(&entry).is_some_and(|m| m.locked.is_none()) {
            self.explain();
        }
        if let Some(m) = self.made.get(&entry).cloned() {
            (self.filter, self.level, self.known, from) = (m.filter, m.level, m.length, m.from);
        }
        if i >= self.len() {
            return;
        }
        self.cut = self.cuts.get(&entry).copied().unwrap_or((0.0, None));
        self.cuts.retain(|e, _| *e >= entry);
        self.heard = (self.leaps.get(&entry).map_or(0.0, |l| l.since), self.cut.0 + from.0);
        (self.tail, self.drain, self.flow, self.run) = ((self.cut.1, false), false, None, true);
        // 這首還沒開始就先載入的下一首，沒有安排過怎麼接，重來一次
        if !self.cuts.is_empty() {
            self.next = None;
        }
        // 同一個檔案的下一段，mpv 不會再通知長度
        self.length();
        self.resume = None;
        self.enter(i, from, after);
    }

    fn enter(&mut self, i: i64, from: (f64, bool), after: &mut After) {
        (self.index, self.base, self.pos, self.counted) = (i, from, from.0, from.1);
        if self.next == Some(i) {
            self.next = None;
        }
        self.unsure = false;
        after.preload = true;
        after.changed = Some(true);
    }

    /// 播完這個檔案要不要直接接下一個；不要的話，等聲音全部播出來才換。
    fn gapless(&self, on: bool) {
        if let Some(l) = &self.link {
            let _ = l.write.send(json!({"command": ["set_property", "file-local-options/gapless-audio", if on { "weak" } else { "no" }]}).to_string() + "\n");
        }
    }

    /// 同一個檔案接著播，過了交界就換到下一首。
    fn cross(&mut self, t: f64, after: &mut After) {
        let Some((id, cut)) = self.flow.as_ref().filter(|f| t >= f.1 .0).map(|f| (f.0, f.1)) else { return };
        let Some(i) = self.following().filter(|i| self.queue.get(*i as usize) == Some(&id)) else { return };
        self.count(true, after);
        self.cut = cut;
        (self.level, self.known) = self.flow.take().map_or((None, None), |f| (f.2.level, f.2.length));
        self.length();
        self.enter(i, (0.0, false), after);
    }

    fn length(&mut self) {
        self.dur = self.known.unwrap_or((self.cut.1.unwrap_or(self.full) - self.cut.0).max(0.0));
    }

    fn check_end(&mut self) {
        // 繞了一圈都解不開
        let round = self.skipped > 0 && (self.repeat == "one" || i64::from(self.skipped) >= self.len());
        // 剛開始就結束的，還來不及問下一首是不是同一張：`preload` 問完再決定
        let pair = self.pair().filter(|_| self.repeat != "one");
        if self.far.is_none() && self.sleep == Some(Sleep::Album) && pair.is_some() && pair != self.asked && self.fails < 5 && !round {
            self.unsure = true;
            return;
        }
        if self.following().is_none() || self.fails >= 5 || round {
            // 睡眠定時停下來的、暫停中讀不到而停下的，電台和自動播放都不可以再接著播
            let slept = matches!(self.sleep, Some(Sleep::Track | Sleep::Album));
            (self.live, self.finished, self.ended) = (false, true, (!slept && !self.paused).then(Instant::now));
            // 閒著、開始、又閒著太快時 mpv 不會再通知；還有預載的歌要播時，開始播就會改回來
            self.idle = true;
            if slept {
                self.sleep = None;
            }
        }
    }

    /// 停在原地。佇列和位置都留著，mpv 之後說的都不算，直到重新載入。
    fn stay(&mut self, why: &str, after: &mut After) {
        let Some(id) = self.current() else { return };
        self.holds += 1;
        self.hold = Some(Hold { n: self.holds, id, pos: self.pos, counted: self.done(), auto: !self.paused && (self.tries as usize) < RETRY.len() });
        self.entry.clear();
        self.made.clear();
        self.cuts.clear();
        (self.flow, self.run, self.drain) = (None, false, false);
        (self.live, self.idle, self.on, self.next, self.error) = (false, true, None, None, Some(why.into()));
        (after.held, after.changed) = (Some(self.holds), Some(true));
    }

    /// 更新前播到哪裡；只有接著播同一首才算。
    fn left(&self, i: i64) -> (f64, bool) {
        let id = usize::try_from(i).ok().and_then(|i| self.queue.get(i));
        self.resume.filter(|r| id == Some(&r.0)).map_or((0.0, false), |r| (r.1, r.2))
    }

    /// 目前這首算過播放次數沒有。停住、還原後、還沒開始播時，`counted` 不是這一首的。
    fn done(&self) -> bool {
        match (self.held(), self.resume) {
            (Some(h), _) => h.counted,
            (_, Some(_)) => self.left(self.index).1,
            _ if self.live && self.on.is_none() => self.base.1,
            _ => self.counted,
        }
    }

    /// 停住的地方；佇列已經換到別首就不算。
    fn held(&self) -> Option<Hold> {
        self.hold.filter(|h| self.current() == Some(h.id))
    }

    /// 播完停著，還停在最後播的那首。
    fn over(&self) -> bool {
        self.finished && !self.live && self.hold.is_none() && self.current().is_some()
    }

    /// 說出跳過的理由。
    fn explain(&mut self) {
        if let Some(w) = self.why.take() {
            (self.error, self.told) = (Some(w.into()), Some(Instant::now()));
        }
    }

    /// 剛說了解不開的理由：馬上就換到下一首了，先留一下，畫面才來得及拿到。
    fn telling(&self) -> bool {
        self.told.is_some_and(|t| t.elapsed() < Duration::from_secs(1))
    }

    /// 剛剛才播完。電台晚一步補進來時可以接著播；隔久了就不會自己出聲，連續放不出來時也不再試。
    fn just_ended(&self) -> bool {
        self.finished && self.fails < 5 && self.ended.is_some_and(|t| t.elapsed() < Duration::from_secs(30))
    }

    /// 聽超過一半或四分鐘，或播到結尾，算一次播放。
    fn count(&mut self, ended: bool, after: &mut After) {
        if !self.counted && (ended || (self.dur > 5.0 && self.pos >= (self.dur / 2.0).min(240.0))) {
            if let Some(id) = self.current() {
                self.counted = true;
                after.played = Some(id);
            }
        }
    }

    fn event(&mut self, m: &Value, after: &mut After) {
        let id = m["playlist_entry_id"].as_i64();
        match m["event"].as_str() {
            // 已經換歌了，才聽到前一首結束
            Some("end-file") if id.is_some() && id != self.on && id != self.early => {}
            Some("end-file") if id.is_some() && id != self.on && m["file_error"] != NO_OUTPUT => self.ended_early = Some(m.clone()),
            Some("property-change") => self.prop(m["name"].as_str().unwrap_or_default(), &m["data"], after),
            Some("start-file") => match id.and_then(|e| Some((e, *self.entry.get(&e)?))) {
                Some((e, i)) => self.started(i, e, after),
                // 改佇列時它剛好換過去了：馬上離開，改播佇列現在的下一首
                None if id.is_some_and(|e| self.outdated.remove(&e)) => {
                    if let Some(l) = &self.link {
                        let _ = l.write.send(json!({"command": ["playlist-next", "force"]}).to_string() + "\n");
                    }
                    after.preload = true;
                }
                None => (self.early, self.ended_early) = (id, None),
            },
            // 濾鏡失效時 mpv 照常出聲，只在記錄裡說；不能讓畫面以為有套用
            Some("log-message") if m["text"].as_str().is_some_and(|t| t.starts_with("Disabling filter")) => {
                self.broken = true;
                crate::log(&format!("濾鏡失效：{}", self.filter));
                after.changed = after.changed.or(Some(false));
            }
            // 自動再試時，真的出聲了才算好；否則每試一次畫面就多一次通知
            Some("file-loaded") => {
                if self.tries == 0 && self.hold.is_none() && !self.telling() {
                    self.error = None;
                }
            }
            Some("end-file") if m["reason"] == "eof" => {
                (self.run, self.idle) = (false, self.idle || self.rest);
                // 還沒換過去就播完了：下一首重新載入
                if self.flow.take().is_some() {
                    self.next = None;
                }
                let short = self.dur > SHORT * 2.0 && self.pos + SHORT < self.dur && self.on.is_some();
                self.count(!short, after);
                if short {
                    self.suspect(true, after);
                }
                self.count(true, after);
                self.check_end();
                // 下一首沒有預先載入成功，現在再載入
                after.preload |= self.live && self.next.is_none();
            }
            Some("end-file") if m["reason"] == "error" && m["file_error"] == NO_OUTPUT => {
                if self.hold.is_none() && id.is_some() && (id == self.on || id == self.early) {
                    self.early = None;
                    self.stay("輸出裝置無法使用", after);
                }
            }
            // 替身只是比較快的走法，打不開不能當成這首壞了
            Some("end-file") if m["reason"] == "error" && self.on.is_some_and(|e| self.leaps.contains_key(&e)) => {
                (self.run, self.flow, self.idle) = (false, None, self.idle || self.rest);
                after.again = self.current().map(|id| (self.turn, self.index, id, (self.pos, self.done())));
            }
            Some("end-file") if m["reason"] == "error" => {
                (self.run, self.idle) = (false, self.idle || self.rest);
                let why = m["file_error"].as_str().unwrap_or("無法播放");
                // 同一個檔案的下一段沒有另外交給 mpv，不清掉的話會以為已經安排好了
                if self.flow.take().is_some() {
                    self.next = None;
                }
                if self.on.and_then(|e| self.made.get(&e)).is_none_or(|m| m.locked.is_none()) {
                    self.suspect(false, after);
                }
                let front = self.on.and_then(|e| self.made.get(&e)).map_or(0, |m| m.front);
                // 每首只看一次；已經跳過標籤的再看一次，標籤可能改過了
                let lost = LOST.into_iter().find(|x| *x == why && self.current().is_some_and(|id| self.tried.insert(id) || front > 0));
                if let Some(why) = lost {
                    // 可能只是前面有標籤，先看過再決定。下一首可能已經接上去了，不能先響一下
                    after.odd = self.current().map(|id| ((self.turn, self.index, id, (self.pos, self.done())), front, why));
                    self.holds += 1;
                    self.next = None;
                    self.entry.clear();
                    if let Some(l) = &self.link {
                        let _ = l.write.send(json!({"command": ["stop"]}).to_string() + "\n");
                    }
                    return;
                }
                self.failed(why, after);
            }
            _ => {}
        }
        // 播完了，替身用不到了
        if m["event"] == "end-file" && id == self.on {
            self.on.map(|e| self.leaps.remove(&e));
        }
    }

    /// 現在這首可能是資料夾斷線才停的：記下斷在哪裡，等一下去看。連續好幾首只看第一首；說好播完就停的不拉回來。
    fn suspect(&mut self, ended: bool, after: &mut After) {
        if self.checking || self.far.is_some() || matches!(self.sleep, Some(Sleep::Track | Sleep::Album)) {
            return;
        }
        let Some(id) = self.current() else { return };
        self.checking = true;
        let from = (self.pos, self.done());
        // 說是播完了但還沒確定，先不記
        let owed = (ended && !self.counted).then_some(id);
        self.counted |= ended;
        after.cut = Some(Cutoff { spot: (self.turn, self.index, id, from), dur: self.dur, owed });
    }

    /// 同一首換個方式再載入一次，不算重新開始：之前連續放不出來的次數要接著算。這時它可能又失敗了，所以是加上去。
    fn carry(&mut self, (fails, skipped): (u32, u32)) {
        self.fails += fails;
        self.skipped += skipped;
    }

    /// 這首放不出來：說出原因，換下一首。
    fn failed(&mut self, why: &str, after: &mut After) {
        // 沒有交給 mpv 的，它只會說讀不到；真正的理由是載入前看出來的
        match self.on.and_then(|e| self.made.get(&e)?.locked) {
            // 不是硬碟斷線，後面的還是要播：一直找到能播的為止
            Some(w) => {
                self.skipped += 1;
                self.why = Some(w);
            }
            None => {
                // 前面跳過的理由不能蓋掉這個
                (self.error, self.why) = (Some(say(why).to_string()), None);
                self.fails += 1;
            }
        }
        self.check_end();
        if !self.live {
            self.explain();
        }
        after.preload |= self.live && self.next.is_none();
        after.changed = Some(true);
    }

    fn prop(&mut self, name: &str, v: &Value, after: &mut After) {
        if name == "idle-active" {
            self.rest = v.as_bool().unwrap_or(false);
        }
        match name {
            "time-pos" | "duration" | "idle-active" if self.hold.is_some() => return,
            "time-pos" => {
                // 已經要換歌、新的還沒開始：說的是前一首的
                if let Some(t) = v.as_f64().filter(|_| self.on.is_some()) {
                    self.heard.1 = self.heard.1.max(t);
                    self.cross(t, after);
                    let t = (t - self.cut.0).max(0.0);
                    self.pos = t;
                    if t > self.base.0 {
                        // 載入成功不算：裡面可能沒有聲音
                        (self.fails, self.skipped) = (0, 0);
                        if !self.telling() && self.error.take().is_some() {
                            after.changed = Some(false);
                        }
                        // 連續放不出來已經停下，預載的這首卻能播：照常接下去
                        if !self.live && self.run && self.following().is_some() {
                            (self.live, self.finished) = (true, false);
                            after.preload = true;
                        }
                    }
                    if t > self.base.0 + 5.0 {
                        self.tries = 0;
                    }
                    self.count(false, after);
                    if self.drain && self.run && self.pos > SETTLED {
                        self.drain = false;
                        self.gapless(false);
                    }
                }
                return;
            }
            // 播完停著時 mpv 說沒有長度：留著最後那首的，還可以拖到中間再播
            "duration" if v.is_null() && !self.live && self.current().is_some_and(|id| self.finished || self.resume.is_some_and(|r| r.0 == id)) => return,
            "duration" => {
                self.full = v.as_f64().unwrap_or(0.0);
                self.length();
            }
            "pause" => self.paused = v.as_bool().unwrap_or(false),
            "idle-active" => self.idle = !self.hushed && v.as_bool().unwrap_or(false),
            "audio-device-list" => self.devices = v.clone(),
            _ => if let Some((_, k)) = WATCH.iter().find(|w| w.0 == name && !w.1.is_empty()) {
                self.out.insert((*k).into(), v.clone());
            },
        }
        after.changed = after.changed.or(Some(false));
    }

    /// 有歌在播或暫停中。剛開始載入時 mpv 還會說是閒著，不能當成停了。
    fn waiting(&self) -> bool {
        self.live && !self.paused && self.pos <= self.base.0 && self.hold.is_none()
    }

    fn going(&self) -> bool {
        !self.idle || self.live
    }

    /// 佇列改過之後，已載入 mpv 的項目換到哪個位置；`None` 是不該再播的。
    fn relocate(&mut self, to: impl Fn(i64) -> Option<i64>) {
        let old = std::mem::take(&mut self.entry);
        for (e, i) in old {
            match to(i) {
                Some(i) => drop(self.entry.insert(e, i)),
                None => drop(self.outdated.insert(e)),
            }
        }
    }

    /// 佇列在 `at` 之後的位置移動 `by`，已載入 mpv 的項目跟著改。
    fn shift(&mut self, at: i64, by: i64) {
        self.entry.values_mut().filter(|i| **i >= at).for_each(|i| *i += by);
    }
}

/// 正在做的操作；`_count` 走的時候才少算一個。
struct Press<'a> {
    _turn: tokio::sync::MutexGuard<'a, ()>,
    _count: Pressing<'a>,
}

struct Pressing<'a>(&'a tokio::sync::watch::Sender<usize>);

impl Drop for Pressing<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

pub struct Player {
    exe: PathBuf,
    null_audio: bool,
    host: Arc<dyn Host>,
    me: Weak<Player>,
    s: Mutex<State>,
    proc: Mutex<Option<Mpv>>,
    ops: tokio::sync::Mutex<()>,  // 使用者的操作一次一個
    pressing: tokio::sync::watch::Sender<usize>, // 正在做、排著隊的操作有幾個
    load: tokio::sync::Mutex<()>, // 更動 mpv 的播放清單
    boot: Arc<tokio::sync::Mutex<()>>, // 正在啟動 mpv
    early: Mutex<Option<oneshot::Receiver<String>>>, // 剛開程式就啟動失敗的原因
    taste: Mutex<Option<Mpv>>, // 猜謎用的，只放一小段
    pub far: far::Desk,
}

/// 照系統分：從 Windows 還原來的 `wasapi/…` 在 Mac 上會變回系統預設，不會卡在找不到裝置。
const SPEAKER: &str = if cfg!(target_os = "macos") { "coreaudio/" } else { "wasapi/" };

/// 真正的喇叭或耳機。mpv 還有寫成檔案的輸出（`pcm`），會蓋掉使用者的檔案，一律不收。
pub fn speaker(name: &str) -> bool {
    name == "auto" || name.starts_with(SPEAKER)
}

/// 交給 mpv 的裝置名稱。Mac 換成獨占時，mpv 只帶得過 79 個位元組的名稱，太長的直接指名獨占的那個輸出。
fn named(device: &str, exclusive: bool) -> String {
    match device.strip_prefix("coreaudio/") {
        Some(d) if exclusive && d.len() > 79 => format!("coreaudio_exclusive/{d}"),
        _ => device.into(),
    }
}

impl Player {
    pub fn new(exe: PathBuf, host: Arc<dyn Host>, saved: Option<&Value>, null_audio: bool) -> Arc<Self> {
        let none = Value::Null;
        let s = saved.unwrap_or(&none);
        let state = State {
            queue: Vec::new(),
            index: -1,
            repeat: repeat_mode(s["repeat"].as_str().unwrap_or("off")),
            volume: s["volume"].as_f64().unwrap_or(100.0).clamp(0.0, 100.0),
            device: s["device"].as_str().filter(|d| speaker(d)).unwrap_or("auto").to_string(),
            exclusive: s["exclusive"].as_bool().unwrap_or(false),
            fine: s["fine"].as_bool().unwrap_or(false),
            pos: 0.0,
            dur: 0.0,
            full: 0.0,
            known: None,
            cut: (0.0, None),
            cuts: HashMap::new(),
            tail: (None, false),
            drain: false,
            flow: None,
            run: false,
            paused: true,
            idle: true,
            rest: true,
            out: Map::new(),
            error: None,
            told: None,
            link: None,
            gen: 0,
            req: 0,
            wait: HashMap::new(),
            entry: HashMap::new(),
            outdated: HashSet::new(),
            next: None,
            early: None,
            ended_early: None,
            counted: false,
            fails: 0,
            live: false,
            finished: false,
            ended: None,
            filter: String::new(),
            level: None,
            broken: false,
            on: None,
            made: HashMap::new(),
            leaps: HashMap::new(),
            spare: None,
            plain: HashSet::new(),
            fronts: HashMap::new(),
            tried: HashSet::new(),
            heard: (0.0, 0.0),
            turn: 0,
            devices: Value::Null,
            resume: None,
            hold: None,
            holds: 0,
            checking: false,
            tries: 0,
            base: (0.0, false),
            closing: false,
            sleep: None,
            same: None,
            asked: None,
            unsure: false,
            still: None,
            slow: false,
            hushed: false,
            finding: 0,
            skipped: 0,
            why: None,
            freed: false,
            far: far::Far::saved(s),
        };
        Arc::new_cyclic(|me| Self {
            exe,
            null_audio,
            host,
            me: me.clone(),
            s: Mutex::new(state),
            proc: Mutex::new(None),
            taste: Mutex::new(None),
            ops: Default::default(),
            pressing: tokio::sync::watch::channel(0).0,
            load: Default::default(),
            boot: Default::default(),
            early: Mutex::default(),
            far: Default::default(),
        })
    }

    /// 還原上次的佇列，不會開始播放。
    pub fn restore(&self, ids: Vec<i64>, index: i64) {
        let mut s = self.st();
        s.index = index.clamp(-1, ids.len() as i64 - 1);
        s.queue = ids;
    }

    /// 現在的歌播到哪裡，交給更新後的程式接著播。
    pub fn resume(&self) -> Value {
        let s = self.st();
        let live = !s.idle || s.resume.is_some() || s.held().is_some();
        s.current().filter(|_| live).map_or(Value::Null, |id| json!({"id": id, "pos": s.pos, "dur": s.dur, "counted": s.done()}))
    }

    /// 佇列還原之後，停在原本的位置；按播放才出聲。
    pub fn resume_from(&self, v: &Value) {
        let mut s = self.st();
        if let (true, Some(pos)) = (v["id"].is_i64() && v["id"].as_i64() == s.current(), v["pos"].as_f64().filter(|p| *p > 0.0)) {
            (s.pos, s.dur, s.resume) = (pos, v["dur"].as_f64().unwrap_or(0.0), s.current().map(|id| (id, pos, v["counted"] == true)));
        }
    }

    fn st(&self) -> MutexGuard<'_, State> {
        self.s.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn after(&self, a: After) {
        if let Some(id) = a.played {
            self.host.played(id);
        }
        if a.preload {
            if let Some(me) = self.me.upgrade() {
                tokio::spawn(async move {
                    if let Err(e) = me.preload().await {
                        crate::log(&format!("預載下一首失敗：{e}"));
                    }
                });
            }
        }
        if let (Some(n), Some(me)) = (a.held, self.me.upgrade()) {
            tokio::spawn(async move { me.recover(n).await });
        }
        if let (Some(x), Some(me)) = (a.again, self.me.upgrade()) {
            tokio::spawn(async move { me.read_it_through(x).await });
        }
        if let Some(x) = a.cut {
            let root = self.host.lookup(x.spot.2).ok().and_then(|p| self.host.root(&p.0));
            match (root, self.me.upgrade()) {
                (Some(root), Some(me)) => drop(tokio::spawn(async move { me.cut_off(x, root).await })),
                _ => { self.st().checking = false; x.owed.into_iter().for_each(|id| self.host.played(id)) }
            }
        }
        if let (Some(x), Some(me)) = (a.odd, self.me.upgrade()) {
            tokio::spawn(async move { me.past_the_tags(x).await });
        }
        if let Some(q) = a.changed {
            self.host.changed(q);
        }
    }

    // ---- mpv 連線 ----

    /// 開程式時用：在背景啟動 `mpv`，畫面不必等它；這時按的播放會等它好了再開始。
    pub fn begin(self: &Arc<Self>) {
        self.far_begin();
        // 現在就佔住，不等背景的工作開始跑：馬上來的操作才知道要等
        let (me, one) = (self.clone(), self.boot.clone().try_lock_owned());
        let job = tokio::spawn(async move { match one { Ok(one) => me.start_with(one).await, Err(_) => me.start().await } });
        let began = Instant::now();
        let (tell, told) = oneshot::channel();
        *self.early.lock().unwrap_or_else(|e| e.into_inner()) = Some(told);
        let me = self.clone();
        tokio::spawn(async move {
            let e = match job.await {
                Ok(Ok(())) => return,
                Ok(Err(e)) => e,
                Err(e) => format!("無法啟動 mpv：{e}"),
            };
            if me.st().closing || began.elapsed() < SOON && tell.send(e.clone()).is_ok() {
                return;
            }
            crate::log(&e);
            me.st().error = Some(e);
            me.host.changed(false);
        });
    }

    /// 等到 `mpv` 剛開就壞掉為止，多半是少了檔案，開著也沒有用。順利啟動，或拖了一陣子才失敗的，都不會回來。
    pub async fn broken(&self) -> String {
        let told = self.early.lock().unwrap_or_else(|e| e.into_inner()).take();
        match told {
            Some(t) => match t.await { Ok(e) => e, Err(_) => std::future::pending().await },
            None => std::future::pending().await,
        }
    }

    pub async fn start(&self) -> Result<()> {
        // 還在啟動時按了播放：等同一個，不要再開第二個
        let one = self.boot.clone().lock_owned().await;
        self.start_with(one).await
    }

    async fn start_with(&self, _one: tokio::sync::OwnedMutexGuard<()>) -> Result<()> {
        if self.connected() {
            return Ok(());
        }
        self.st().closing = false;
        let first = self.launch(cfg!(windows) && media_controls()).await;
        if first.is_ok() || !cfg!(windows) || !media_controls() || self.st().closing {
            return first;
        }
        // 舊版 mpv 不認得新的參數時會自己結束。只是啟動得慢就不能算，不然之後每個 mpv 都少了這個參數，
        // 打不開檔案時可能永遠不會結束
        let old = self.proc().as_mut().is_some_and(Mpv::failed);
        let again = self.launch(!old).await;
        OLD_MPV.store(old && again.is_ok(), Ordering::SeqCst);
        again
    }

    async fn launch(&self, quiet: bool) -> Result<()> {
        let name = pipe_name();
        let mut args: Vec<String> = ["--idle=yes", "--no-video", "--no-config", "--no-terminal", "--force-window=no", "--audio-display=no",
            "--gapless-audio=weak", "--input-default-bindings=no", "--input-media-keys=no", "--load-scripts=no", "--ytdl=no",
            "--cover-art-auto=no", "--sub-auto=no", "--audio-client-name=Rondo", "--volume-max=100"].iter().chain(&SAFE_OPEN).map(|s| s.to_string()).collect();
        {
            let s = self.st();
            args.extend([format!("--input-ipc-server={name}"), format!("--volume={}", s.level_for_mpv()), format!("--audio-device={}", named(&s.device, s.exclusive)),
                         format!("--audio-exclusive={}", if s.exclusive { "yes" } else { "no" })]);
            if s.fine {
                args.extend(RESAMPLE.iter().map(|(k, long, _)| format!("--{k}={long}")));
            }
        }
        if self.null_audio {
            args.push("--ao=null".into());
        }
        if quiet {
            args.push(NO_MEDIA.into());
        }
        let mpv = Mpv::spawn(&self.exe, &args).map_err(|e| format!("無法啟動 mpv：{e}"))?;
        *self.proc() = Some(mpv);
        let mut pipe = None;
        let end = Instant::now() + BOOT;
        while Instant::now() < end && !self.st().closing {
            if let Ok(p) = open_pipe(&name).await {
                pipe = Some(p);
                break;
            }
            if self.proc().as_mut().is_none_or(Mpv::ended) {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        let (read, mut write) = tokio::io::split(pipe.ok_or("無法連上 mpv")?);
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let gen = {
            let mut s = self.st();
            s.gen += 1;
            // 播到播放機時，這兩個記的是它的清單；mpv 這時才開好、當掉重開都不能動
            if s.far.is_none() {
                s.entry.clear();
                s.on = None;
            }
            s.outdated.clear();
            s.made.clear();
            s.leaps.clear();
            s.cuts.clear();
            (s.next, s.early, s.flow, s.run) = (None, None, None, false);
            (s.still, s.freed) = (None, false);
            s.link = Some(Link { gen: s.gen, write: tx });
            s.gen
        };
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if write.write_all(line.as_bytes()).await.is_err() || write.flush().await.is_err() {
                    break;
                }
            }
        });
        let me = self.me.clone();
        tokio::spawn(async move {
            let mut read = BufReader::new(read);
            let mut buf = Vec::new();
            while matches!(read.read_until(b'\n', &mut buf).await, Ok(n) if n > 0) {
                let Some(me) = me.upgrade() else { return };
                if let Ok(m) = serde_json::from_str(&String::from_utf8_lossy(&buf)) {
                    me.message(m, gen);
                }
                buf.clear();
            }
            if let Some(me) = me.upgrade() {
                me.lost(gen);
            }
        });
        for (i, p) in WATCH.iter().enumerate() {
            self.cmd(json!(["observe_property", i + 1, p.0])).await?;
        }
        self.cmd(json!(["request_log_messages", "error"])).await?;
        let me = self.me.clone();
        tokio::spawn(async move {
            let (mut last, mut still, mut slow) = (None, 0, 0);
            loop {
                sleep(Duration::from_secs(1)).await;
                let Some(me) = me.upgrade() else { return };
                let (now, told) = {
                    let mut s = me.st();
                    if s.link.as_ref().is_none_or(|l| l.gen != gen) {
                        return;
                    }
                    // 聲音不從 mpv 出來，由 `far.rs` 自己看
                    if s.far.is_some() {
                        (last, still, slow) = (None, 0, 0);
                        continue;
                    }
                    slow = if s.waiting() { slow + 1 } else { 0 };
                    let told = s.slow != (slow >= SLOW);
                    s.slow = slow >= SLOW;
                    // 還沒出聲的不算：硬碟或網路磁碟可能正在醒來
                    ((s.live && !s.paused && !s.idle && s.pos > s.base.0).then_some((s.on, s.pos)), told)
                };
                if told {
                    me.host.changed(false);
                }
                still = if now.is_some() && now == last { still + 1 } else { 0 };
                last = now;
                if still == STALL {
                    me.host.broke();
                    crate::log("播放停住了，重開輸出裝置");
                    let _ = me.cmd(json!(["ao-reload"])).await;
                } else if still == STALL * 4 {
                    crate::log("播放一直停住，重開播放核心");
                    me.kill();
                }
            }
        });
        Ok(())
    }

    fn kill(&self) {
        if let Some(m) = self.proc().as_mut() {
            m.kill();
        }
    }

    /// 停住之後：讓 mpv 停下來，過一會兒從原來的位置再試。
    async fn recover(&self, n: i64) {
        let wait = {
            let _one = self.load.lock().await;
            let (mine, linked, wait) = { let s = self.st(); (s.hold.filter(|h| h.n == n), s.link.is_some(), RETRY.get(s.tries as usize).copied()) };
            let Some(h) = mine else { return };
            if linked {
                let _ = self.cmd(json!(["stop"])).await;
            }
            crate::log(&format!("播放停在 {:.1} 秒：{}", h.pos, self.st().error.clone().unwrap_or_default()));
            if h.auto {
                self.host.broke();
            }
            wait.filter(|_| h.auto)
        };
        let Some(wait) = wait else { return };
        sleep(Duration::from_secs(wait)).await;
        let _op = self.op().await;
        self.again(n).await;
    }

    /// 從停住的地方再試一次；使用者已經做了別的事就算了。
    async fn again(&self, n: i64) {
        let (h, i, tries) = {
            let s = self.st();
            let Some(h) = s.held().filter(|h| h.n == n && h.auto && !s.closing) else { return };
            (h, s.index, s.tries + 1)
        };
        let r = self.jump_from(i, false, (h.pos, h.counted), tries).await;
        if let Err(e) = r {
            {
                let mut s = self.st();
                if s.hold.is_none() && s.current() == Some(h.id) {
                    s.hold = Some(Hold { auto: false, ..h });
                    (s.live, s.idle, s.error) = (false, true, Some(e));
                }
            }
            self.host.changed(true);
        }
    }

    /// 讀不到的時候，看是不是整個資料夾斷線。平常的跳過照樣進行；真的斷線才拉回原來那首停著，回來了從那裡接著播。
    async fn cut_off(&self, x: Cutoff, root: PathBuf) {
        let gone = away(root.clone()).await;
        self.st().checking = false;
        let (turn, i, id, from) = x.spot;
        let paid = || x.owed.into_iter().for_each(|id| self.host.played(id));
        if !gone {
            return paid();
        }
        let n = {
            let _op = self.op().await;
            let Some(i) = self.near(i, id) else { return paid() };
            // 接下來有別的資料夾的歌就不必等這一個：平常的跳過會走到那裡
            let ahead: Vec<i64> = { let s = self.st(); s.queue.iter().skip(i as usize + 1).take(5).copied().collect() };
            if ahead.into_iter().any(|id| self.host.lookup(id).ok().and_then(|p| self.host.root(&p.0)).is_some_and(|r| r != root)) {
                return paid();
            }
            let mut after = After::default();
            {
                let mut s = self.st();
                let on = s.live && s.run && s.pos > s.base.0 + SHORT;
                if s.turn != turn || s.closing || s.far.is_some() || s.hold.is_some() || on {
                    drop(s);
                    return paid();
                }
                (s.index, s.pos, s.dur, s.base, s.counted, s.on) = (i, from.0, x.dur, from, from.1, None);
                (s.fails, s.skipped, s.tries, s.finished, s.ended, s.resume, s.live) = (0, 0, 0, false, None, None, true);
                (s.early, s.ended_early, s.why) = (None, None, None);
                s.stay(AWAY, &mut after);
            }
            let n = after.held.take();
            if self.st().link.is_some() {
                let _ = self.cmd(json!(["stop"])).await;
            }
            crate::log(&format!("播放停在 {:.1} 秒：{AWAY}", from.0));
            self.after(after);
            n
        };
        let mine = || self.st().hold.is_some_and(|h| Some(h.n) == n && h.auto);
        if mine() {
            self.host.broke();
        }
        for _ in 0..LOOK.1 {
            sleep(LOOK.0).await;
            if !mine() {
                return;
            }
            if !away(root.clone()).await {
                let _op = self.op().await;
                if let Some(n) = n {
                    self.again(n).await;
                }
                return;
            }
        }
        if mine() {
            self.settle();
        }
    }

    /// 替身打不開：改用原檔，從同一個地方再載入一次。使用者已經換了別首就算了。
    async fn read_it_through(&self, (turn, i, id, from): Spot) {
        let _op = self.op().await;
        let Some(i) = self.near(i, id) else { return };
        let path = self.host.lookup(id).map(|x| x.0).unwrap_or_default();
        let (paused, fails) = {
            let mut s = self.st();
            if s.turn != turn || s.closing {
                return;
            }
            crate::log("從中間開始播失敗，改從頭讀");
            s.plain.insert(path);
            (s.paused, (s.fails, s.skipped))
        };
        if let Err(e) = self.jump_from(i, paused, from, 0).await {
            crate::log(&format!("改從頭讀也失敗：{e}"));
        }
        self.st().carry(fails);
    }

    /// 放不出來的，前面可能疊著 ID3 標籤：新的 FFmpeg 只有幾種格式會跳過。聲音不是從 `front` 開始的，換到對的地方再載入一次同一首；
    /// 是的話就是真的放不出來，照平常的方式換下一首。
    async fn past_the_tags(&self, ((turn, i, id, from), front, why): (Spot, u64, &'static str)) {
        let path = self.host.lookup(id).map(|x| x.0).unwrap_or_default();
        let file = PathBuf::from(&path);
        let seen = timeout(PATIENCE, tokio::task::spawn_blocking(move || crate::tags::front(&file))).await.ok().and_then(|r| r.ok());
        if let Some(Ok(n)) = seen.filter(|n| *n != Ok(front)) {
            self.st().fronts.insert(path, n);
            let _op = self.op().await;
            let (same, paused, fails) = { let s = self.st(); (s.turn == turn && !s.closing, s.paused, (s.fails, s.skipped)) };
            if !same {
                return;
            }
            if let Some(i) = self.near(i, id) {
                crate::log("前面有標籤，跳過再載入一次");
                if let Err(e) = self.jump_from(i, paused, from, 0).await {
                    crate::log(&format!("跳過標籤也打不開：{e}"));
                }
                self.st().carry(fails);
                return;
            }
        }
        let mut after = After::default();
        {
            let mut s = self.st();
            if s.turn != turn {
                return;
            }
            (s.early, s.ended_early) = (None, None);
            // 掃描之後換成解不開的了
            if let (Some(Err(w)), Some(on)) = (seen, s.on) {
                s.made.entry(on).and_modify(|m| m.locked = Some(w));
            }
            // 說好播完這首就停的不補
            let fifth = s.fails == 4 && s.following().is_some();
            s.failed(why, &mut after);
            // 平常這時第六首早就載入好了，會接著試它；剛才是我們拿掉的，要補回來才和平常一樣
            if fifth && s.fails == 5 && s.following().is_some() {
                (s.live, s.finished, s.ended) = (true, false, None);
                after.preload = true;
            }
        }
        self.after(after);
    }

    fn proc(&self) -> MutexGuard<'_, Option<Mpv>> {
        self.proc.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn message(&self, m: Value, gen: u64) {
        let mut after = After::default();
        {
            let mut s = self.st();
            if s.link.as_ref().is_none_or(|l| l.gen != gen) {
                return;
            }
            if m.get("event").is_some() && s.far.is_some() {
                s.aside(&m);
            } else if m.get("event").is_some() {
                s.event(&m, &mut after);
            } else if let Some(tx) = m["request_id"].as_i64().and_then(|r| s.wait.remove(&r)) {
                let _ = tx.send(m);
            }
        }
        self.after(after);
    }

    fn lost(&self, gen: u64) {
        let mut after = After::default();
        {
            let mut s = self.st();
            if s.link.as_ref().is_none_or(|l| l.gen != gen) {
                return;
            }
            s.link = None;
            s.wait.clear();
            // 播放機照樣在播，和 mpv 沒有關係
            if s.far.is_some() {
                return;
            }
            if s.live && !s.closing {
                s.stay("播放核心異常結束", &mut after);
            }
            (s.live, s.idle) = (false, true);
        }
        after.changed = after.changed.or(Some(false));
        self.after(after);
    }

    /// 等了很久都沒有回應：這時聲音也早就停了，佇列和它也可能對不上。結束它，下次操作會重新啟動。
    fn give_up(&self, gen: u64) {
        if self.st().link.as_ref().is_some_and(|l| l.gen == gen) {
            crate::log("播放核心沒有回應，已結束它");
            drop(self.proc().take());
            self.lost(gen);
        }
    }

    /// 使用者的操作一次一個。按了就先讓正在等硬碟的知道，不必等它。
    async fn op(&self) -> Press<'_> {
        self.pressing.send_modify(|n| *n += 1);
        let count = Pressing(&self.pressing);
        Press { _turn: self.ops.lock().await, _count: count }
    }

    /// 和播哪一首無關的操作（音量、重複）：正在等硬碟的不必為了它放棄，它也不必等。
    async fn beside(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        if self.st().finding > 0 { None } else { Some(self.ops.lock().await) }
    }

    /// 等替身做好。硬碟太久沒有回應時，`swap`（換歌）先讓正在響的那首停下來，和直接換過去一樣；
    /// 等的時候有人按了別的就不等了，用原檔。`mine`：叫這個的是使用者的操作，自己也算一個；預載的不算。
    async fn patiently(&self, mut job: tokio::task::JoinHandle<Option<Leap>>, swap: bool, mine: usize) -> Option<Leap> {
        self.st().finding += 1;
        let found = async {
            // 連按好幾次時，後面還有人排著就一刻都不等
            let mut bell = self.pressing.subscribe();
            tokio::select! {
                r = timeout(MOMENT, &mut job) => if let Ok(r) = r { return r.ok()? },
                _ = bell.wait_for(|n| mine > 0 && *n > mine) => return None,
            }
            if swap {
                self.st().hushed = true;
                let _ = self.cmd(json!(["stop"])).await;
            }
            tokio::select! {
                r = timeout(PATIENCE * 2, &mut job) => r.ok()?.ok()?,
                _ = bell.wait_for(|n| *n > mine) => None,
            }
        }.await;
        self.st().finding -= 1;
        found
    }

    async fn alive(&self) -> Result<()> {
        if self.st().link.is_none() {
            self.start().await?;
        }
        Ok(())
    }

    /// 有沒有在執行；正在啟動的先等它好。改設定時用：那一個帶的是舊的設定。
    async fn up(&self) -> bool {
        drop(self.boot.lock().await);
        self.connected()
    }

    fn connected(&self) -> bool {
        self.st().link.is_some()
    }

    async fn cmd(&self, args: Value) -> Result<Value> {
        let (req, gen, mut rx) = {
            let mut s = self.st();
            s.req += 1;
            let (req, gen) = (s.req, s.gen);
            let link = s.link.as_ref().ok_or("mpv 未執行")?;
            link.write.send(json!({"command": args, "request_id": req}).to_string() + "\n").map_err(|_| "mpv 已結束")?;
            let (tx, rx) = oneshot::channel();
            s.wait.insert(req, tx);
            (req, gen, rx)
        };
        // 分兩段等：電腦睡眠的時間也會算進去，醒來後至少再給它一段
        let mut got = timeout(PATIENCE, &mut rx).await;
        if got.is_err() {
            got = timeout(PATIENCE, &mut rx).await;
        }
        let mut r = match got {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => return Err("mpv 已結束".into()),
            Err(_) => {
                self.st().wait.remove(&req);
                self.give_up(gen);
                return Err("播放核心沒有回應".into());
            }
        };
        match r["error"].as_str() {
            Some("success") => Ok(r["data"].take()),
            e => Err(format!("mpv {}: {}", args[0].as_str().unwrap_or_default(), e.unwrap_or("?"))),
        }
    }

    /// 測試用：直接對 mpv 下指令，模擬裝置拔除與當掉。
    #[doc(hidden)]
    pub async fn poke(&self, args: Value) -> Result<Value> {
        self.cmd(args).await
    }

    // ---- 佇列 ----

    fn at(&self, i: i64) -> Option<i64> {
        self.st().queue.get(usize::try_from(i).ok()?).copied()
    }

    /// 佇列第 `i` 首要用的濾鏡。`fresh`：不是接在正在播的後面。
    fn make(&self, i: i64, fresh: bool, from: (f64, bool)) -> Made {
        let (device, at, last) = { let s = self.st(); (s.device.clone(), s.around(i), s.level.clone().filter(|_| !fresh)) };
        let mut level = at.and_then(|at| self.host.level(at, last.as_ref()));
        let id = self.at(i);
        Made { filter: self.host.filter(&device, id, level.as_mut()).unwrap_or_default(), level, from, length: id.and_then(|id| self.host.length(id)), locked: None, front: 0 }
    }

    /// 替下一首安排現在這個檔案怎麼結束。同一個檔案緊接著的下一段就直接播下去，回傳真，不必再載入；
    /// 下一首要從檔案中間開始時，先等現在的聲音全部播出來。
    async fn join(&self, n: Option<i64>) -> Result<bool> {
        let (now, cut, tail) = {
            let mut s = self.st();
            s.flow = None;
            let Some(now) = s.current().filter(|_| s.run) else { return Ok(false) };
            (now, s.cut, s.tail)
        };
        let next = match n.and_then(|n| self.at(n)) {
            Some(id) => self.host.cut(id)?.map(|c| (id, c)),
            None => None,
        };
        // 絕大多數是一般的檔案，不必多做什麼
        if next.is_none() && tail == (cut.1, false) {
            return Ok(false);
        }
        let flow = match next {
            // 增益不同的不能這樣接：換濾鏡對不準交界
            Some((id, c)) if cut.1 == Some(c.0) && self.host.lookup(id)?.0 == self.host.lookup(now)?.0 => Some((id, c, self.make(n.unwrap_or(-1), false, (0.0, false)))),
            _ => None,
        }.filter(|f| f.2.filter == self.st().filter);
        let want = (flow.as_ref().map_or(cut.1, |f| f.1 .1), flow.is_none() && next.is_some_and(|n| n.1 .0 > 0.0));
        if want.0 != tail.0 {
            let end = want.0.map_or("none".into(), |t| format!("{t:.9}"));
            self.cmd(json!(["set_property", "file-local-options/end", end])).await?;
        }
        let mut s = self.st();
        // 途中已經播完或換了一首
        if !s.run || s.current() != Some(now) || s.cut != cut {
            return Ok(false);
        }
        if want.1 != tail.1 {
            if want.1 && s.pos <= SETTLED {
                s.drain = true;
            } else if !std::mem::take(&mut s.drain) {
                s.gapless(!want.1);
            }
        }
        (s.tail, s.flow) = (want, flow);
        Ok(s.flow.is_some())
    }

    /// `holds` 是決定要預載時的停住次數；之後又停住過，就不能再加。
    async fn load(&self, i: i64, mode: &str, from: (f64, bool), holds: Option<i64>) -> Result<()> {
        let broke = |s: &State| holds.is_some_and(|n| n != s.holds);
        let id = self.at(i).ok_or("找不到這首歌")?;
        let (mut path, ext, mut cut) = match self.host.lookup(id).and_then(|(p, e)| Ok((p, e, self.host.cut(id)?))) {
            Ok(x) => x,
            // 還有歌在播，下次再試
            Err(e) if self.st().run => return Err(e),
            // 輪到它了還是查不到：和檔案不見了一樣，由 mpv 回報後換下一首
            Err(e) => {
                crate::log(&format!("查不到要播的歌：{e}"));
                (NOWHERE.into(), String::new(), None)
            }
        };
        let mut made = self.make(i, mode == "replace", from);
        // 有版權鎖、要密碼的：mpv 照樣解，放出來是很大聲的雜音
        if crate::tags::newer(&ext) {
            made.locked = self.host.barred(&path);
        }
        // 聲音前面有標籤、mpv 之前放不出來的
        let mut front = self.st().fronts.get(&path).copied().unwrap_or(0);
        if crate::tags::newer(&ext) && ext != "tak" && made.locked.is_none() && front == 0 {
            // 硬碟醒著就看一眼檔案：剛換成有版權鎖的，音樂庫還不知道；WMA 前面有標籤的，mpv 不會說認不出來，只會說錯長度或沒有聲音
            let file = PathBuf::from(crate::library::long(&path));
            match timeout(GLANCE, tokio::task::spawn_blocking(move || crate::tags::opened(&file))).await {
                Ok(Ok(Ok(n))) => front = n,
                Ok(Ok(Err(why))) => made.locked = Some(why),
                _ => {}
            }
        }
        made.front = front;
        if made.locked.is_some() {
            (path, cut) = (NOWHERE.into(), None);
        }
        // 濾鏡一定要寫，空的也要：前一首播放中改過的設定不能留給這一首
        let mut opts = json!({"af": made.filter});
        if matches!(ext.as_str(), "dsf" | "dff" | "iso") {
            opts["audio-samplerate"] = json!(DSD_RATE);
            // DSD 的超音波雜訊很多，維持原本較早開始衰減的濾波器
            RESAMPLE.iter().for_each(|(k, _, plain)| opts[*k] = json!(plain));
        }
        if ext == "iso" {
            // SACD 從這台電腦自己的位址讀，mpv 會當成網路，每次一開就抓 150 MB；留十秒左右，硬碟停頓一下也不會斷
            (opts["demuxer-max-bytes"], opts["demuxer-max-back-bytes"]) = (json!("32MiB"), json!("8MiB"));
        }
        let start = cut.map_or(0.0, |c| c.0);
        let mut stand = None;
        // 有 `start` 時 mpv 一載入就跳過去，會丟掉前一首還沒播出來的聲音，所以從頭播的不寫
        if start > 0.0 || from.0 > 0.5 {
            let at = if from.0 > 0.5 { start + from.0 } else { start };
            opts["start"] = json!(format!("{at:.9}"));
            if let Some(t) = ahead(&ext, at) {
                opts["hr-seek-demuxer-offset"] = json!(format!("{t:.3}"));
            }
            if ext == "tak" && !self.st().plain.contains(&path) {
                let spare = self.st().spare.take().filter(|x| x.0 == path && x.1 == at);
                stand = match spare {
                    Some(x) => Some(x.2),
                    None => {
                        let song = PathBuf::from(&path);
                        self.patiently(tokio::task::spawn_blocking(move || Leap::new(&song, at)), mode == "replace", usize::from(mode == "replace")).await
                    }
                };
                if stand.is_some() {
                    // 播放核心把替身的網址當成網路上的，不關掉的話會一直往前抓
                    opts["cache"] = json!("no");
                }
            }
        }
        if let Some(w) = wider(&ext) {
            w.into_iter().for_each(|(k, v)| opts[k] = json!(v));
        }
        if sought(&ext) {
            opts["stream-buffer-size"] = json!(BIG);
        }
        if let Some(to) = cut.and_then(|c| c.1) {
            opts["end"] = json!(format!("{to:.9}"));
        }
        if broke(&self.st()) {
            return Ok(());
        }
        let url = stand.as_ref().map_or_else(|| crate::leap::from(Path::new(&path), front), |l| l.url().to_string());
        // 還在載入就拉進度的，要照這一個判斷，不能看前一個檔案讀過哪裡
        if mode == "replace" {
            self.st().heard = (stand.as_ref().map_or(0.0, |l| l.since), start + from.0);
        }
        let r = self.cmd(json!(["loadfile", url, mode, -1, opts])).await.inspect_err(|_| {
            let mut s = self.st();
            if std::mem::take(&mut s.hushed) {
                s.idle = true;
            }
        })?;
        let eid = r["playlist_entry_id"].as_i64().ok_or("mpv 版本太舊，需要 0.38 以上")?;
        let mut after = After::default();
        {
            let mut s = self.st();
            // 等回覆的時候輸出壞了：mpv 可能已經自己換到預載的這首，不能跟著過去
            if broke(&s) {
                s.early = None;
                return Ok(());
            }
            s.hushed = false;
            s.entry.insert(eid, i);
            s.made.insert(eid, made);
            if let Some(l) = stand {
                s.leaps.insert(eid, l);
            }
            if let Some(c) = cut {
                s.cuts.insert(eid, c);
            }
            if s.early == Some(eid) {
                s.early = None;
                let ended = s.ended_early.take().map(|m| (m, s.idle));
                s.started(i, eid, &mut after);
                if let Some((m, idle)) = ended {
                    s.idle = idle;
                    s.event(&m, &mut after);
                }
            }
        }
        self.after(after);
        Ok(())
    }

    async fn preload(&self) -> Result<()> {
        if self.far_dirty() {
            return Ok(());
        }
        let _one = self.load.lock().await;
        // 等的時候換到播放機了：現在加進去 mpv 會直接播起來，兩邊一起響
        if self.far_dirty() {
            return Ok(());
        }
        let pair = { let s = self.st(); s.pair().filter(|_| s.sleep == Some(Sleep::Album)) };
        let same = pair.filter(|(a, b)| self.host.album(*a).is_some_and(|x| self.host.album(*b) == Some(x)));
        let over = {
            let mut s = self.st();
            (s.same, s.asked) = (same, pair);
            // 等著問的那首結束了，後面不是同一張
            let over = std::mem::take(&mut s.unsure) && s.live && s.following().is_none();
            if over {
                s.check_end();
                if !s.live {
                    s.explain();
                }
            }
            over
        };
        if over {
            self.host.changed(true);
        }
        let (n, holds) = {
            let s = self.st();
            if s.link.is_none() || s.index < 0 || !s.live {
                return Ok(());
            }
            let n = s.following();
            if n.is_some() && n == s.next {
                return Ok(());
            }
            (n, s.holds)
        };
        self.cmd(json!(["playlist-clear"])).await?;
        {
            let mut s = self.st();
            // 等回覆的時候停住了：mpv 正閒著，現在加進去它會直接播起來
            if s.holds != holds {
                return Ok(());
            }
            // 前一次預載的不會再輪到，替身用不到了
            if let Some(on) = s.on {
                s.leaps.retain(|e, _| *e <= on);
            }
            s.next = n;
        }
        let joined = self.join(n).await.unwrap_or_else(|e| {
            crate::log(&format!("安排下一首失敗：{e}"));
            false
        });
        let Some(n) = n.filter(|_| !joined) else { return Ok(()) };
        // 沒載入成功就不算準備好了，下次還會再試
        self.load(n, "append-play", (0.0, false), Some(holds)).await.inspect_err(|_| self.st().next = None)
    }

    async fn jump(&self, i: i64, paused: bool) -> Result<()> {
        let from = self.st().left(i);
        self.jump_from(i, paused, from, 0).await
    }

    async fn jump_from(&self, i: i64, paused: bool, from: (f64, bool), tries: u32) -> Result<()> {
        if self.far_jump(i, paused, from) {
            return Ok(());
        }
        {
            let _one = self.load.lock().await;
            self.alive().await?;
            if !paused {
                self.take_back().await?;
            }
            {
                let mut s = self.st();
                s.entry.clear();
                s.outdated.clear();
                // 只有接著播同一首才從原本的位置開始
                s.resume = s.resume.filter(|r| s.queue.get(i as usize) == Some(&r.0));
                // 舊曲目遲到的進度不能算在新曲目上；真正開始播放時才重新計算
                (s.on, s.early, s.flow, s.run) = (None, None, None, false);
                if tries == 0 {
                    (s.error, s.why) = (None, None);
                }
                s.turn += 1;
                (s.skipped, s.unsure) = (0, false);
                (s.next, s.index, s.pos, s.fails, s.live, s.finished, s.counted) = (None, i, from.0, 0, true, false, true);
                (s.hold, s.tries, s.base) = (None, tries, from);
                // 先記下來：指令送出去時播放核心剛好當掉，重開後也不可以自己出聲
                s.paused |= paused;
            }
            self.cmd(json!(["set_property", "pause", paused])).await?;
            self.st().paused = paused;
            self.load(i, "replace", from, None).await?;
        }
        self.host.changed(true);
        // 查不到的會自己換到後面那首；後面沒有了才算失敗
        let last = { let s = self.st(); s.index == i && s.following().is_none() };
        match self.at(i).filter(|_| last) {
            Some(id) => self.host.lookup(id).and_then(|_| self.host.cut(id)).map(drop),
            None => Ok(()),
        }
    }

    pub async fn play(&self, ids: Vec<i64>, index: i64, shuffle: bool) -> Result<()> {
        self.play_for(ids, index, shuffle, || false).await
    }

    /// 放好之後，要求的人已經走了（`gone`）就不出聲。在同一個鎖裡做完，這中間別人按的播放才不會被停掉。
    pub(crate) async fn play_for(&self, ids: Vec<i64>, index: i64, shuffle: bool, gone: impl Fn() -> bool) -> Result<()> {
        let _op = self.op().await;
        let r = self.play_now(ids, index, shuffle).await;
        if !gone() {
            return r;
        }
        self.settle();
        if self.playing() { self.toggle_now().await.and(r) } else { r }
    }

    async fn play_now(&self, mut ids: Vec<i64>, index: i64, shuffle: bool) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut index = index.clamp(0, ids.len() as i64 - 1);
        if shuffle {
            fastrand::shuffle(&mut ids);
            index = 0;
        }
        {
            let mut s = self.st();
            s.entry.clear();
            (s.queue, s.index, s.resume) = (ids, index, None); // 使用者自己選的，從頭播
        }
        self.jump(index, false).await
    }

    /// 從別的播放位置接手：整個佇列、位置，以及是不是正在播。
    pub async fn take_over(&self, ids: Vec<i64>, index: i64, pos: f64, paused: bool, repeat: &str, counted: bool) -> Result<()> {
        let _op = self.op().await;
        if ids.is_empty() {
            return Ok(());
        }
        let index = index.clamp(0, ids.len() as i64 - 1);
        {
            let mut s = self.st();
            s.entry.clear();
            (s.queue, s.index, s.repeat, s.resume) = (ids, index, repeat_mode(repeat), None);
        }
        self.jump_from(index, paused, (pos.max(0.0), counted), 0).await
    }

    pub async fn add(&self, ids: Vec<i64>, after: bool) -> Result<()> {
        self.insert(ids, |s| if after { s.index + 1 } else { s.len() }).await
    }

    /// 放到佇列的第 `at` 個位置之前。
    pub async fn add_at(&self, ids: Vec<i64>, at: i64) -> Result<()> {
        self.insert(ids, |_| at).await
    }

    async fn insert(&self, ids: Vec<i64>, place: impl Fn(&State) -> i64) -> Result<()> {
        let _op = self.op().await;
        if self.st().queue.is_empty() {
            return self.play_now(ids, 0, false).await;
        }
        {
            let mut s = self.st();
            let at = place(&s).clamp(0, s.len());
            s.shift(at, ids.len() as i64);
            if at <= s.index {
                s.index += ids.len() as i64;
            }
            s.queue.splice(at as usize..at as usize, ids);
        }
        self.requeue().await
    }

    /// 電台補進佇列的歌。輪到自己時 `still` 不成立（使用者已經改播別的），就什麼都不做。
    pub async fn extend(&self, mut ids: Vec<i64>, still: impl Fn() -> bool) -> Result<bool> {
        let _op = self.op().await;
        let resume = {
            let mut s = self.st();
            // 選歌途中使用者可能剛好加了同一首
            let ahead: HashSet<i64> = s.queue[(s.index + 1).clamp(0, s.len()) as usize..].iter().copied().collect();
            ids.retain(|i| !ahead.contains(i));
            if ids.is_empty() || s.queue.is_empty() || !still() {
                return Ok(false);
            }
            let first = s.len();
            s.queue.extend(ids);
            s.just_ended().then_some((first, s.fails))
        };
        if let Some((first, fails)) = resume {
            self.jump(first, false).await?;
            // 一直放不出來的次數要接著算，不會沒完沒了
            let mut s = self.st();
            s.fails = s.fails.max(fails);
            return Ok(true);
        }
        // 只是接在後面，已經預載的下一首不必重來
        self.preload().await?;
        self.host.changed(true);
        Ok(true)
    }

    /// 正在播的歌不中斷，後面換成新的清單；沒有在播這首時從頭播放。
    pub async fn keep_or_play(&self, id: i64) -> Result<()> {
        let _op = self.op().await;
        let kept = {
            let mut s = self.st();
            let on = s.current() == Some(id) && s.live && !s.idle;
            if on {
                let i = s.index;
                s.queue.truncate(i as usize + 1);
                s.relocate(|x| (x <= i).then_some(x));
            }
            on
        };
        if kept { self.requeue().await } else { self.play_now(vec![id], 0, false).await }
    }

    async fn requeue(&self) -> Result<()> {
        if self.far_dirty() {
            self.host.changed(true);
            return Ok(());
        }
        {
            let _one = self.load.lock().await;
            if self.connected() {
                self.cmd(json!(["playlist-clear"])).await?;
            }
            self.st().next = None;
        }
        self.preload().await?;
        self.host.changed(true);
        Ok(())
    }

    /// 把第 `i` 首移到第 `to` 首之前；`id` 不符表示畫面上的佇列已經過時。
    pub async fn shift_to(&self, i: i64, id: i64, to: i64) -> Result<()> {
        let _op = self.op().await;
        self.shift_now(i, id, to).await
    }

    /// 把一首移到 `before` 那首之前（沒有就是最後面）；位置過時了就找最近的同一首。回傳兩首有沒有都找到。
    pub async fn shift_song(&self, i: i64, id: i64, to: i64, before: Option<i64>) -> Result<bool> {
        let _op = self.op().await;
        let (Some(i), Some(to)) = (self.near(i, id), before.map_or(Some(i64::MAX), |b| self.near(to, b))) else { return Ok(false) };
        self.shift_now(i, id, to).await.map(|()| true)
    }

    async fn shift_now(&self, i: i64, id: i64, to: i64) -> Result<()> {
        {
            let mut s = self.st();
            if usize::try_from(i).ok().and_then(|n| s.queue.get(n)) != Some(&id) {
                return Err("佇列已經變動，請再試一次".into());
            }
            let to = to.clamp(0, s.len());
            let to = if to > i { to - 1 } else { to };
            if to == i {
                return Ok(());
            }
            s.queue.remove(i as usize);
            s.queue.insert(to as usize, id);
            let moved = |x: i64| match x {
                _ if x == i => to,
                _ if x > i && x <= to => x - 1,
                _ if x < i && x >= to => x + 1,
                _ => x,
            };
            s.index = moved(s.index);
            s.entry.values_mut().for_each(|x| *x = moved(*x));
        }
        self.requeue().await
    }

    pub fn shot(&self) -> Shot {
        let s = self.st();
        Shot { ids: s.queue.clone(), index: s.index, pos: s.pos, dur: s.dur, live: (s.live && !s.idle) || s.held().is_some(), paused: s.paused, counted: s.done(), hush: true, over: s.over() }
    }

    /// 回到某一刻的佇列。`stay` 時正在播的歌只要還在裡面就不中斷；不然要剛好停在同一首才不中斷。
    pub async fn back(&self, to: &Shot, stay: bool) -> Result<()> {
        let _op = self.op().await;
        if to.ids.is_empty() {
            return self.clear_now().await;
        }
        let index = to.index.clamp(-1, to.ids.len() as i64 - 1);
        let kept = {
            let mut s = self.st();
            // 停住等裝置、重開後停在中間的也算在播，位置要留著
            let now = s.current().filter(|_| (s.live && !s.idle) || (stay && (s.held().is_some() || s.resume.is_some())));
            let here = now.and_then(|id| {
                let same = to.ids.iter().enumerate().filter(|x| *x.1 == id).map(|x| x.0 as i64);
                same.min_by_key(|i| (i - index).abs()).filter(|i| stay || *i == index)
            });
            if let Some(i) = here {
                let old = s.index;
                s.relocate(|x| (x == old).then_some(i));
                (s.queue, s.index) = (to.ids.clone(), i);
            }
            here.is_some()
        };
        if kept {
            return self.requeue().await;
        }
        if !to.live || index < 0 {
            // 那時沒有在播：放回去，但不出聲
            self.clear_now().await?;
            {
                let mut s = self.st();
                (s.queue, s.index) = (to.ids.clone(), index);
                s.resume = s.current().filter(|_| to.pos > 0.0).map(|id| (id, to.pos, to.counted));
                (s.pos, s.dur) = s.resume.map_or((0.0, 0.0), |r| (r.1, to.dur));
                // 播完的不是停在中間，再按播放是從頭
                if to.over && s.resume.take().is_some() {
                    s.finished = true;
                }
            }
            self.host.changed(true);
            return Ok(());
        }
        let paused = {
            let mut s = self.st();
            s.entry.clear();
            (s.queue, s.index) = (to.ids.clone(), index);
            to.paused || to.hush && s.paused
        };
        self.jump_from(index, paused, (to.pos, to.counted), 0).await
    }

    pub async fn remove(&self, i: i64) -> Result<()> {
        let _op = self.op().await;
        self.remove_now(i).await
    }

    /// 移除畫面上按到的那一首，回傳有沒有找到。
    pub async fn remove_song(&self, i: i64, id: i64) -> Result<bool> {
        let _op = self.op().await;
        let Some(i) = self.near(i, id) else { return Ok(false) };
        self.remove_now(i).await.map(|()| true)
    }

    /// 按下去之前佇列可能已經變動：從原來的位置找最近的同一首。
    fn near(&self, i: i64, id: i64) -> Option<i64> {
        let s = self.st();
        s.queue.iter().enumerate().filter(|x| *x.1 == id).map(|x| x.0 as i64).min_by_key(|x| (x - i).abs())
    }

    async fn remove_now(&self, i: i64) -> Result<()> {
        let (current, live, paused, to) = {
            let mut s = self.st();
            if i < 0 || i >= s.len() {
                return Ok(());
            }
            let current = i == s.index;
            s.queue.remove(i as usize);
            s.relocate(|x| (x != i).then_some(if x > i { x - 1 } else { x }));
            if i < s.index {
                s.index -= 1;
            }
            let to = i.min(s.len() - 1);
            if current && !s.live && to >= 0 {
                // 換到的這首還沒播過，不能沿用前一首的位置與結束的狀態
                (s.index, s.resume, s.finished, s.error) = (to, None, false, None);
                (s.pos, s.dur, s.counted, s.base) = (0.0, 0.0, false, (0.0, false));
            }
            if current {
                s.hold = None;
            }
            (current, s.live, s.paused, to)
        };
        if to < 0 {
            return self.clear_now().await;
        }
        if current && !live {
            self.host.changed(true);
            return Ok(());
        }
        if current {
            return self.jump(to, paused).await;
        }
        self.requeue().await
    }

    pub async fn clear(&self) -> Result<()> {
        let _op = self.op().await;
        self.clear_now().await
    }

    async fn clear_now(&self) -> Result<()> {
        {
            let _one = self.load.lock().await;
            {
                let mut s = self.st();
                s.queue.clear();
                s.entry.clear();
                (s.index, s.next, s.live, s.finished, s.hold) = (-1, None, false, false, None);
                s.turn += 1;
                // 「這首」「這張」已經不在了
                s.sleep = s.sleep.filter(|x| matches!(x, Sleep::At(_)));
            }
            if !self.far_clear() && self.connected() {
                self.cmd(json!(["stop"])).await?;
            }
        }
        self.host.changed(true);
        Ok(())
    }

    /// 同一首歌換了編號。
    pub fn renumber(&self, ids: &HashMap<i64, i64>) {
        {
            let mut s = self.st();
            for id in s.queue.iter_mut() {
                *id = ids.get(id).copied().unwrap_or(*id);
            }
            // 記住位置的那首也要跟著，否則裝置回來時認不出是同一首
            let to = |id: i64| ids.get(&id).copied().unwrap_or(id);
            s.hold = s.hold.map(|h| Hold { id: to(h.id), ..h });
            s.resume = s.resume.map(|(id, pos, counted)| (to(id), pos, counted));
            s.same = s.same.map(|(a, b)| (to(a), to(b)));
            if let Some(f) = &mut s.flow {
                f.0 = to(f.0);
            }
        }
        self.host.changed(true);
    }

    /// 重新掃描後，拿掉已經不存在的歌。
    pub async fn prune(&self, alive: impl Fn(i64) -> bool) -> Result<()> {
        let _op = self.op().await;
        // 先一次拿掉目前這首以外的，五萬首的佇列也不必一首一首處理
        let (gone, current_gone, live, index) = {
            let mut s = self.st();
            let index = s.index;
            let mut map = Vec::with_capacity(s.queue.len());
            let mut kept = Vec::with_capacity(s.queue.len());
            for (i, id) in s.queue.iter().enumerate() {
                let keep = i as i64 == index || alive(*id);
                map.push(keep.then_some(kept.len() as i64));
                if keep {
                    kept.push(*id);
                }
            }
            let gone = kept.len() < s.queue.len();
            let current_gone = s.current().is_some_and(|id| !alive(id));
            if gone {
                s.queue = kept;
                s.index = usize::try_from(index).ok().and_then(|i| map.get(i).copied().flatten()).unwrap_or(-1);
                s.relocate(|i| usize::try_from(i).ok().and_then(|x| map.get(x).copied().flatten()));
            }
            (gone, current_gone, s.live, s.index)
        };
        // 沒有在播：這首也拿掉，換到後面那首，但不出聲
        if current_gone && !live {
            return self.remove_now(index).await;
        }
        // 正在播的檔案不見了：讓它播完，不切斷聲音
        if !gone {
            return Ok(());
        }
        if self.st().queue.is_empty() {
            return self.clear_now().await;
        }
        self.requeue().await
    }

    pub async fn shuffle_rest(&self) -> Result<()> {
        let _op = self.op().await;
        {
            let mut s = self.st();
            let from = (s.index + 1) as usize;
            fastrand::shuffle(&mut s.queue[from..]);
            s.relocate(|x| (x < from as i64).then_some(x));
        }
        self.requeue().await
    }

    pub async fn goto(&self, i: i64) -> Result<()> {
        let _op = self.op().await;
        if i < 0 || i >= self.st().len() {
            return Ok(());
        }
        self.jump(i, false).await
    }

    /// 從畫面上按到的那一首開始播。
    pub async fn goto_song(&self, i: i64, id: i64) -> Result<()> {
        let _op = self.op().await;
        match self.near(i, id) { Some(i) => self.jump(i, false).await, None => Ok(()) }
    }

    pub async fn next(&self) -> Result<()> {
        let _op = self.op().await;
        let to = {
            let s = self.st();
            match s.index + 1 {
                i if i < s.len() => i,
                _ if s.repeat == "all" && !s.queue.is_empty() => 0,
                _ => return Ok(()),
            }
        };
        self.jump(to, false).await
    }

    pub async fn prev(&self) -> Result<()> {
        let _op = self.op().await;
        let (pos, index, over) = { let s = self.st(); (s.pos, s.index, s.over()) };
        match pos > 4.0 || index <= 0 {
            // 播完了：從頭再播一次最後那首
            true if over => self.jump(index, false).await,
            true => self.seek_now(0.0).await,
            false => {
                // 解不開的會自己換到下一首：停在那裡就永遠退不過去
                let mut to = index - 1;
                while to > 0 && self.barred(to) {
                    to -= 1;
                }
                self.jump(to, false).await
            }
        }
    }

    /// 佇列的第 `i` 首音樂庫記著不能播。
    fn barred(&self, i: i64) -> bool {
        self.at(i).and_then(|id| self.host.lookup(id).ok()).is_some_and(|(path, ext)| crate::tags::newer(&ext) && self.host.barred(&path).is_some())
    }

    pub async fn toggle(&self) -> Result<()> {
        let _op = self.op().await;
        self.toggle_now().await
    }

    /// 媒體鍵分開送「播放」和「暫停」；已經是那樣就不動。
    pub async fn set_playing(&self, on: bool) -> Result<()> {
        let _op = self.op().await;
        if !on {
            self.settle();
        }
        if self.playing() == on { Ok(()) } else { self.toggle_now().await }
    }

    /// 獨占時別的程式都沒有聲音，暫停一陣子就先放開。每秒叫一次。
    async fn let_go(&self) {
        if self.is_far() {
            return;
        }
        let due = |s: &mut State| {
            if !(s.exclusive && s.paused && !s.freed && !s.idle && s.link.is_some()) {
                s.still = None;
                return false;
            }
            s.still.get_or_insert_with(Instant::now).elapsed() >= REST
        };
        if !due(&mut self.st()) {
            return;
        }
        let _op = self.ops.lock().await;
        if !due(&mut self.st()) {
            return;
        }
        (self.st().freed, self.st().still) = (true, None);
        // 換輸出時，已經送出去還沒播的那一小段會不見：回到停下來的地方
        let free = async {
            let at = self.cmd(json!(["get_property", "time-pos"])).await?;
            self.open_as(false).await?;
            let id = self.st().current();
            let ext = id.and_then(|id| self.host.lookup(id).ok()).map_or(String::new(), |x| x.1);
            self.aim(&ext, at.as_f64().unwrap_or(0.0)).await;
            self.cmd(json!(["seek", at, "absolute+exact"])).await
        };
        if let Err(e) = free.await {
            crate::log(&format!("暫停時放不開輸出裝置：{e}"));
        }
    }

    /// 跳過去之前：直接跳不準的格式要先跳到前面多少。
    async fn aim(&self, ext: &str, at: f64) {
        if let Some(o) = ahead(ext, at) {
            let _ = self.cmd(json!(["set_property", "file-local-options/hr-seek-demuxer-offset", o])).await;
        }
    }

    async fn open_as(&self, exclusive: bool) -> Result<()> {
        self.set_exclusive(exclusive).await?;
        self.cmd(json!(["ao-reload"])).await.map(drop)
    }

    /// 名稱會跟著獨占變的裝置要一起換。
    async fn set_exclusive(&self, on: bool) -> Result<()> {
        let d = self.home();
        let long = named(&d, true) != d;
        // 每改一項 mpv 就重開一次輸出，所以先換成獨占也打得開的名稱
        if long && on {
            self.cmd(json!(["set_property", "audio-device", named(&d, true)])).await?;
        }
        self.cmd(json!(["set_property", "audio-exclusive", on])).await?;
        if long && !on {
            self.cmd(json!(["set_property", "audio-device", d])).await?;
        }
        Ok(())
    }

    /// 要出聲了：把讓出去的裝置拿回來。
    async fn take_back(&self) -> Result<()> {
        if !std::mem::take(&mut self.st().freed) {
            return Ok(());
        }
        let on = self.exclusive();
        // 重開輸出會丟掉已經準備好的那一小段：和放開時一樣，回到停下來的地方
        let at = self.cmd(json!(["get_property", "time-pos"])).await.ok().filter(Value::is_number);
        self.open_as(on).await?;
        if let Some(at) = at {
            let _ = self.cmd(json!(["seek", at, "absolute+exact"])).await;
        }
        Ok(())
    }

    async fn pause(&self, on: bool) -> Result<()> {
        if self.far_pause(on) {
            return Ok(());
        }
        if !on {
            self.unsample();
            self.take_back().await?;
        }
        // 沒有回應時也記下來：重開播放核心後不可以自己又播起來
        let r = self.cmd(json!(["set_property", "pause", on])).await.map(drop);
        self.st().paused = on;
        // 送出去時它剛好停了：也不要自己再試
        if on {
            self.settle();
        }
        r
    }

    /// 不再自己重試；要播時由使用者按。
    fn settle(&self) {
        let mut s = self.st();
        if let Some(h) = &mut s.hold {
            h.auto = false;
        }
        // 剛播完、電台正要接下去的也不接了
        s.ended = None;
    }

    async fn toggle_now(&self) -> Result<()> {
        let (jump, paused, from) = {
            let s = self.st();
            let from = s.held().map(|h| (h.pos, h.counted));
            let more = s.finished && s.index + 1 < s.len();
            let stopped = (s.link.is_none() && s.far.is_none()) || !s.going();
            if stopped && s.queue.is_empty() {
                return Ok(());
            }
            let to = (s.index + more as i64).max(0);
            (stopped.then_some(to), s.paused, from.unwrap_or_else(|| s.left(to)))
        };
        match jump {
            Some(i) => self.jump_from(i, false, from, 0).await,
            None => self.pause(!paused).await,
        }
    }

    pub async fn seek(&self, t: f64) -> Result<()> {
        let _op = self.op().await;
        self.seek_now(t).await
    }

    async fn seek_now(&self, mut t: f64) -> Result<()> {
        {
            let mut s = self.st();
            // 播完了：記住要從哪裡開始，和重開之後停在中間一樣，按播放才出聲
            if let Some(id) = s.current().filter(|_| s.over()) {
                (s.resume, s.finished) = (Some((id, 0.0, s.counted)), false);
                t = t.min((s.dur - 0.5).max(0.0));
            }
            let kept = s.idle && (s.left(s.index).0 > 0.0 || !s.live && s.resume.is_some_and(|r| s.current() == Some(r.0)));
            if s.hold.is_some() || kept {
                if let Some(h) = &mut s.hold {
                    h.pos = t.max(0.0);
                }
                if let Some(r) = &mut s.resume {
                    r.1 = t.max(0.0);
                }
                s.pos = t.max(0.0);
                drop(s);
                self.host.changed(false);
                return Ok(());
            }
        }
        if self.far_seek(t.max(0.0)) {
            return Ok(());
        }
        if self.connected() && self.st().going() {
            let t = t.max(0.0);
            let (id, begin) = { let s = self.st(); (s.current(), s.cut.0) };
            let (path, ext) = id.and_then(|id| self.host.lookup(id).ok()).unwrap_or_default();
            // 舊的 Musepack 跳到最前面會少掉 0.8 秒，重新載入才是從頭
            if ext == "mpc" && begin + t < 1.0 {
                let (i, paused, counted) = { let s = self.st(); (s.index, s.paused, s.done()) };
                return self.jump_from(i, paused, (0.0, counted), 0).await;
            }
            if ext == "tak" && self.leaping(&path, begin + t).await {
                let (i, paused, counted) = { let s = self.st(); (s.index, s.paused, s.done()) };
                return self.jump_from(i, paused, (t, counted), 0).await;
            }
            // 歌還在載入時 mpv 不收：等一下再送。中途換了歌或停住就算了
            let (song, end) = (self.now(), Instant::now() + Duration::from_secs(2));
            loop {
                let (ready, from) = { let s = self.st(); (!s.idle && (s.on.is_some() || ahead(&ext, t).is_none()), s.cut.0) };
                // 每次都重設：檔案還沒開始載入時設的不算數，mpv 也不收
                if ready {
                    self.aim(&ext, t + from).await;
                }
                let sent = if ready { self.cmd(json!(["seek", t + from, "absolute+exact"])).await.map(drop) } else { Err("歌還沒載入好".into()) };
                match sent {
                    Ok(()) => break,
                    Err(e) if !self.connected() || Instant::now() > end => return Err(e),
                    Err(_) => sleep(Duration::from_millis(30)).await,
                }
                if self.now() != song {
                    return Ok(());
                }
            }
            {
                let mut s = self.st();
                // 拖到比開始播的地方更前面：從這裡重新算有沒有在前進。
                // 要從頭讀到那裡的，讀到之前不是停住，不能因此重開輸出
                (s.pos, s.base.0) = (t, if sought(&ext) { t } else { s.base.0.min(t) });
            }
            self.host.changed(false);
        }
        Ok(())
    }

    /// 拉到檔案的第 `to` 秒，要不要換一個替身重新載入：在替身沒有聲音的那一段裡一定要，往後拉很遠的比較快。
    async fn leaping(&self, path: &str, to: f64) -> bool {
        let ((from, until), full, plain, on) = { let s = self.st(); (s.heard, s.full, s.plain.contains(path), s.on) };
        // 還沒載入好的，記著的是前一首的
        if to < from || on.is_none() {
            return true;
        }
        if plain || to <= until {
            return false;
        }
        let song = PathBuf::from(path);
        let job = tokio::task::spawn_blocking(move || {
            let n = std::fs::metadata(crate::library::long(song.to_str()?)).ok()?.len() as f64;
            // 不遠的讀過去就好
            if (to - until) * n / full.max(1.0) < NEARBY { None } else { Leap::new(&song, to) }
        });
        let Some(l) = self.patiently(job, false, 1).await else { return false };
        self.st().spare = Some((path.into(), to, l));
        true
    }

    /// 正在播或正要播的是哪一首；停住時沒有。
    fn now(&self) -> Option<(i64, i64)> {
        let s = self.st();
        s.current().filter(|_| s.going() && s.hold.is_none()).map(|id| (s.index, id))
    }

    pub async fn set_repeat(&self, mode: &str) -> Result<()> {
        let op = self.beside().await;
        self.st().repeat = repeat_mode(mode);
        if op.is_none() {
            self.host.changed(false);
        }
        self.preload().await?;
        self.host.changed(false);
        Ok(())
    }

    pub async fn set_volume(&self, v: f64) -> Result<()> {
        let _op = self.beside().await;
        let v = v.clamp(0.0, 100.0);
        if self.far_volume(v) {
            return Ok(());
        }
        self.st().volume = v;
        self.alive().await?;
        self.tell_volume().await?;
        self.host.changed(false);
        Ok(())
    }

    /// 播到播放機時，從它現在的音量加減 `by`；不是的話什麼都不做，回傳假。
    pub async fn nudge_volume(&self, by: f64) -> bool {
        let _op = self.beside().await;
        self.far_nudge(by.clamp(-100.0, 100.0))
    }

    async fn tell_volume(&self) -> Result<()> {
        let v = self.st().level_for_mpv();
        self.cmd(json!(["set_property", "volume", v])).await.map(drop)
    }

    /// 只留版本號，例如 `0.41.0`；mpv 沒在執行時不為此啟動它。
    pub async fn version(&self) -> Option<String> {
        let v = self.cmd(json!(["get_property", "mpv-version"])).await.ok()?;
        let v = v.as_str()?.split_whitespace().find_map(|w| w.trim_start_matches('v').split('-').next().filter(|w| w.starts_with(|c: char| c.is_ascii_digit())))?;
        Some(v.to_string())
    }

    pub async fn devices(&self) -> Result<Value> {
        let _op = self.op().await;
        self.alive().await?;
        self.cmd(json!(["get_property", "audio-device-list"])).await
    }

    /// `again` 為真時音量平衡也照新裝置的設定重算。
    pub async fn set_output(&self, device: Option<String>, exclusive: Option<bool>, again: bool) -> Result<()> {
        if let Some(d) = device.as_deref().filter(|d| far::is(d)) {
            return self.far_choose(d, None).await;
        }
        let _op = self.op().await;
        if self.is_far() {
            return self.far_home(device, exclusive, again).await;
        }
        self.output_now(device, exclusive, again).await
    }

    async fn output_now(&self, device: Option<String>, exclusive: Option<bool>, again: bool) -> Result<()> {
        self.alive().await?;
        if let Some(d) = &device {
            // `null` 只在沒有音效裝置的測試裡用
            let test = self.null_audio && d == "null";
            let all = self.cmd(json!(["get_property", "audio-device-list"])).await?;
            if !test && !(speaker(d) && all.as_array().is_some_and(|a| a.iter().any(|x| x["name"] == json!(d)))) {
                return Err("沒有這個輸出裝置".into());
            }
        }
        if let Some(on) = exclusive {
            (self.st().exclusive, self.st().freed) = (on, false);
            self.set_exclusive(on).await?;
            self.tell_volume().await?;
        }
        let device = device.unwrap_or_else(|| self.home());
        // 先換好濾鏡再換裝置，新裝置不會先出聲才套用
        let on = self.apply_filter(&device, again).await?;
        // 暫停太久讓出去的，要出聲時才換回獨占
        let exclusive = { let s = self.st(); s.exclusive && !s.freed };
        self.cmd(json!(["set_property", "audio-device", named(&device, exclusive)])).await?;
        self.st().device = device.clone();
        self.cmd(json!(["ao-reload"])).await?;
        self.catch_up(&device, again, on).await?;
        // 還在等原來的裝置時換了輸出，就馬上從那裡接著播
        let waiting = { let mut s = self.st(); s.tries = 0; s.held().map(|h| h.n) };
        if let Some(n) = waiting {
            self.again(n).await;
        }
        self.host.changed(false);
        Ok(())
    }

    // ---- 睡眠定時 ----

    pub async fn set_sleep(&self, to: Option<Sleep>) -> Result<()> {
        let _op = self.op().await;
        {
            // 沒有歌的時候，「這首」「這張」沒有意義，不能留給之後播的
            let mut s = self.st();
            s.sleep = to.filter(|x| matches!(x, Sleep::At(_)) || !s.queue.is_empty());
        }
        self.preload().await?;
        self.host.changed(false);
        Ok(())
    }

    pub fn sleep(&self) -> Option<Sleep> {
        self.st().sleep
    }

    /// 時間到了就暫停。每秒叫一次。
    pub async fn doze(&self) {
        self.let_go().await;
        let due = |s: &State| matches!(s.sleep, Some(Sleep::At(t)) if t <= Instant::now());
        if !due(&self.st()) {
            return;
        }
        let _op = self.ops.lock().await;
        {
            let mut s = self.st();
            if !due(&s) {
                return;
            }
            s.sleep = None;
        }
        self.settle();
        if !self.far_doze() && self.connected() {
            if let Err(e) = self.pause(true).await {
                crate::log(&format!("睡眠定時：{e}"));
            }
        }
        self.host.changed(false);
    }

    /// 正在播的這首換成現在該用的濾鏡。`again` 為真時音量平衡也重算，否則沿用這首已經決定的。
    /// 回傳套到的是哪一個 mpv 項目。
    async fn apply_filter(&self, device: &str, again: bool) -> Result<Option<i64>> {
        // 剛好在換曲時，套到的可能是下一首；對不上就再做一次
        for _ in 0..3 {
            let (on, id, at, kept, now, idle) = { let s = self.st(); (s.on, s.current(), s.around(s.index), s.level.clone(), s.filter.clone(), s.idle) };
            let mut level = if again { at.and_then(|at| self.host.level(at, None)) } else { kept };
            let mut f = self.host.filter(device, id, level.as_mut()).unwrap_or_default();
            let mut fresh = false;
            // 內容沒變就不動，播放中的聲音不會斷；沒有在播時，下一次載入會帶著新的
            if now != f && !idle {
                fresh = true;
                if let Err(e) = self.cmd(json!(["af", "set", f])).await {
                    // 套不上時寧可不用，不能因此換不了裝置，也不能留著別的裝置的設定
                    crate::log(&format!("濾鏡無法套用：{e}"));
                    self.cmd(json!(["af", "set", ""])).await?;
                    f.clear();
                    level = None;
                }
            }
            let mut s = self.st();
            if s.on == on {
                (s.filter, s.level) = (f, level);
                s.broken &= !fresh;
                return Ok(on);
            }
        }
        Ok(None)
    }

    /// 套好濾鏡之後，下一首也照新的重新載入。途中剛好換歌時，那首是照舊設定載入的，再套一次。
    async fn catch_up(&self, device: &str, again: bool, mut on: Option<i64>) -> Result<()> {
        for _ in 0..3 {
            self.renext().await?;
            if self.st().on == on {
                break;
            }
            on = self.apply_filter(device, again).await?;
        }
        Ok(())
    }

    /// 已經預載的下一首照現在的設定重新載入。
    async fn renext(&self) -> Result<()> {
        if self.is_far() {
            return Ok(());
        }
        {
            let _one = self.load.lock().await;
            if self.st().next.take().is_none() || !self.connected() {
                return Ok(());
            }
            self.cmd(json!(["playlist-clear"])).await?;
        }
        self.preload().await
    }

    /// 等化器或音量平衡的設定變了。
    pub async fn refilter(&self) -> Result<()> {
        let _op = self.op().await;
        // 播放機拿到的是原檔，濾鏡只在電腦出聲時用；切回電腦時會重新載入
        if !self.is_far() && self.up().await {
            let (device, before) = { let s = self.st(); (s.device.clone(), s.filter.is_empty()) };
            let on = self.apply_filter(&device, true).await?;
            // 輸出格式只在開始播放時決定。開或關時重開輸出，開著時才不會被截成 16 bit，關掉時才會回到原樣
            if before != self.st().filter.is_empty() && !self.st().idle {
                self.cmd(json!(["ao-reload"])).await?;
            }
            self.catch_up(&device, true, on).await?;
        }
        self.host.changed(false);
        Ok(())
    }

    /// 剛分析好一首：下一首的增益若因此不同就重新預載。正在播的這首不動，免得播到一半變大聲。
    pub async fn relevel(&self) -> Result<()> {
        let _op = self.ops.lock().await;
        let stale = {
            let (device, id, at, last, made, left) = {
                let s = self.st();
                let Some(n) = s.next else { return Ok(()) };
                let made = s.entry.iter().filter(|(_, i)| **i == n).map(|(e, _)| *e).max().and_then(|e| s.made.get(&e).cloned());
                let made = s.flow.as_ref().map(|f| f.2.clone()).or(made);
                (s.device.clone(), s.queue.get(n as usize).copied(), s.around(n), s.level.clone(), made, s.dur - s.pos)
            };
            let mut level = at.and_then(|at| self.host.level(at, last.as_ref()));
            let filter = self.host.filter(&device, id, level.as_mut()).unwrap_or_default();
            // 快要換曲了就算了，不拿無縫冒險
            left > 5.0 && made.is_some_and(|m| m != Made { filter, level, ..m.clone() })
        };
        if stale { self.renext().await } else { Ok(()) }
    }

    // ---- 狀態 ----

    pub fn settings(&self) -> Value {
        let s = self.st();
        let mut v = json!({"repeat": s.repeat, "volume": s.volume, "device": s.device, "exclusive": s.exclusive, "fine": s.fine});
        if let Some(f) = &s.far {
            f.settings(&mut v);
        }
        v
    }

    pub fn state(&self) -> Value {
        let s = self.st();
        let device = s.devices.as_array().into_iter().flatten().find(|d| d["name"] == s.out.get("device").cloned().unwrap_or_default()).and_then(|d| d["description"].as_str());
        let sleep = s.sleep.map(|x| match x {
            Sleep::At(t) => json!({"mode": "time", "left": t.saturating_duration_since(Instant::now()).as_secs_f64().ceil()}),
            Sleep::Track => json!({"mode": "track"}),
            Sleep::Album => json!({"mode": "album"}),
        });
        let mut v = json!({"sleep": sleep, "track": s.current(), "index": s.index, "count": s.queue.len(), "pos": round2(s.pos), "dur": s.dur,
               "playing": !s.paused && !s.idle, "idle": s.idle, "out": s.out, "error": s.error, "slow": s.slow, "device_name": device,
               "level": s.level.as_ref().map(Level::json), "broken": s.broken,
               "repeat": s.repeat, "volume": s.volume, "device": s.device, "exclusive": s.exclusive, "fine": s.fine});
        if let Some(f) = &s.far {
            f.state(&mut v);
        }
        v
    }

    pub fn queue(&self) -> (Vec<i64>, i64) {
        let s = self.st();
        (s.queue.clone(), s.index)
    }

    /// 目前這首是不是已經算過一次播放。
    pub fn counted(&self) -> bool {
        self.st().done()
    }

    /// 該出聲了卻還沒讀到聲音：剛換歌，或硬碟正忙。
    pub fn starving(&self) -> bool {
        let s = self.st();
        s.slow || s.waiting()
    }

    pub fn playing(&self) -> bool {
        let s = self.st();
        !s.paused && s.going()
    }

    /// 佇列正在進行（包含暫停）或剛播完，而且後面沒有了。
    pub fn ending(&self) -> bool {
        let s = self.st();
        (s.live || s.just_ended()) && !matches!(s.sleep, Some(Sleep::Track | Sleep::Album)) && s.repeat == "off" && s.index + 1 >= s.len()
    }

    /// 這首歌套用的濾鏡；空的表示音訊路徑和沒有等化器時完全相同。
    pub fn filter(&self) -> String {
        self.st().filter.clone()
    }

    pub fn volume(&self) -> f64 {
        let s = self.st();
        s.far.as_ref().map_or(s.volume, |f| f.volume())
    }

    /// 重新取樣用比較長的濾波器，從下一次開始播放生效。
    pub async fn set_fine(&self, on: bool) -> Result<()> {
        let _op = self.op().await;
        self.st().fine = on;
        if self.up().await {
            for (k, long, plain) in RESAMPLE {
                self.cmd(json!(["set_property", k, if on { long } else { plain }])).await?;
            }
        }
        self.host.changed(false);
        Ok(())
    }

    pub fn exclusive(&self) -> bool {
        self.st().exclusive
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    pub fn device(&self) -> String {
        let s = self.st();
        s.far.as_ref().map_or_else(|| s.device.clone(), |f| f.id.clone())
    }

    /// 電腦上的輸出裝置；選了播放機時，是切回來會用的那個。
    pub fn home(&self) -> String {
        self.st().device.clone()
    }

    pub fn position(&self) -> (f64, f64) {
        let s = self.st();
        (round2(s.pos), s.dur)
    }

    /// 另外放一小段，從頭開始放 `long` 秒：先暫停正在播的，用同一個裝置、音量與濾鏡，不進清單、不算播放次數。
    pub async fn sample(&self, id: i64, long: f64) -> Result<()> {
        self.unsample();
        self.set_playing(false).await?;
        // 獨占著的裝置要先放開，不然另一個打不開
        let rest = { let mut s = self.st(); let on = s.exclusive && s.paused && !s.freed && !s.idle; if on { s.still = Instant::now().checked_sub(REST) } on };
        if rest {
            self.let_go().await;
        }
        let (path, _) = self.host.lookup(id)?;
        if let Some(why) = self.host.barred(&path) {
            return Err(why.into());
        }
        let from = self.host.cut(id)?.map_or(0.0, |c| c.0);
        let (device, volume) = { let s = self.st(); (named(&s.device, false), s.level_for_mpv()) };
        let mut level = self.host.level(Around { prev: None, id, next: None }, None);
        let filter = self.host.filter(&device, Some(id), level.as_mut()).unwrap_or_default();
        let mut args: Vec<String> = ["--no-video", "--no-config", "--no-terminal", "--force-window=no", "--audio-display=no", "--input-default-bindings=no", "--input-media-keys=no", "--load-scripts=no",
            "--ytdl=no", "--cover-art-auto=no", "--sub-auto=no", "--audio-client-name=Rondo", "--volume-max=100", "--audio-exclusive=no"].iter().chain(&SAFE_OPEN).map(|s| s.to_string()).collect();
        args.extend([format!("--volume={volume}"), format!("--audio-device={device}"), format!("--start={from:.3}"), format!("--length={long:.3}"), format!("--af={filter}")]);
        if self.null_audio {
            args.push("--ao=null".into());
        }
        args.extend(["--".into(), path]);
        let mpv = Mpv::spawn(&self.exe, &no_media(&args)).map_err(|e| format!("無法啟動 mpv：{e}"))?;
        *self.taste.lock().unwrap_or_else(|e| e.into_inner()) = Some(mpv);
        Ok(())
    }

    /// 那一小段不放了。
    pub fn unsample(&self) {
        self.taste.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    pub async fn stop(&self) {
        self.unsample();
        self.st().closing = true;
        let _op = self.op().await;
        self.far_quit().await;
        if self.connected() {
            let _ = self.cmd(json!(["quit"])).await;
            for _ in 0..60 {
                if self.proc().as_mut().is_none_or(Mpv::ended) {
                    break;
                }
                sleep(Duration::from_millis(50)).await;
            }
        }
        self.proc().take();
        self.st().link = None;
    }
}

fn repeat_mode(mode: &str) -> String {
    if matches!(mode, "all" | "one") { mode } else { "off" }.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn long_mac_names_go_straight_to_exclusive() {
        let (fit, long) = (format!("coreaudio/{}", "a".repeat(79)), format!("coreaudio/{}", "a".repeat(80)));
        for name in ["auto", "wasapi/{1}", &fit, &format!("wasapi/{long}")] {
            assert_eq!((named(name, true), named(name, false)), (name.to_string(), name.to_string()));
        }
        assert_eq!((named(&long, true), named(&long, false)), (format!("coreaudio_exclusive/{}", "a".repeat(80)), long));
    }

    /// tests/test_hostile.py：test_mpv_not_taken_from_current_folder
    #[test]
    fn mpv_not_taken_from_current_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (here, good) = (tmp.path().join("音樂"), tmp.path().join("bin"));
        for d in [&here, &good] {
            fs::create_dir(d).unwrap();
            fs::write(d.join(EXE), "").unwrap();
        }
        let find = |first: &[PathBuf], path: &[&Path]| find_in(first, path.iter().map(|p| p.to_path_buf()), Some(&here));
        assert_eq!(find(&[], &[Path::new(""), Path::new("."), Path::new("音樂"), &here]), None);
        assert_eq!(find(&[], &[Path::new("."), &here, &good]), Some(good.join(EXE)));
        assert_eq!(find(&[PathBuf::from(EXE)], &[]), None);
        assert_eq!(find(&[here.join("沒有"), good.join(EXE)], &[]), Some(good.join(EXE)));
    }

    struct Quiet;
    impl Host for Quiet {
        fn lookup(&self, _: i64) -> Result<(String, String)> { Ok(("/沒有這個檔案.flac".into(), "flac".into())) }
        fn changed(&self, _: bool) {}
        fn played(&self, _: i64) {}
    }

    struct Two;
    impl Host for Two {
        fn lookup(&self, id: i64) -> Result<(String, String)> { Ok((format!("/{id}.flac"), "flac".into())) }
        fn changed(&self, _: bool) {}
        fn played(&self, _: i64) {}
    }

    /// mpv 還在但沒有回應：不能每個操作都白等，之後要能重新啟動。
    #[tokio::test]
    async fn unresponsive_mpv_is_replaced() {
        let Some(exe) = find_mpv() else {
            assert!(std::env::var_os("RONDO_REQUIRE").is_none(), "找不到 mpv");
            return;
        };
        let p = Player::new(exe, Arc::new(Quiet), None, true);
        p.start().await.unwrap();
        let pid = |p: &Player| p.proc().as_ref().map(|m| m.child.id());
        let old = pid(&p);
        // 指令送得出去，但永遠等不到回覆
        let (tx, _hold) = mpsc::unbounded_channel();
        p.st().link.as_mut().unwrap().write = tx;
        assert_eq!(p.set_volume(50.0).await, Err("播放核心沒有回應".into()));
        assert_eq!(p.state()["playing"], false);
        p.set_volume(60.0).await.unwrap();
        assert!(old.is_some() && pid(&p).is_some() && pid(&p) != old);
        p.stop().await;
    }

    /// 假裝正在播佇列的第一首；回傳送給 mpv 的指令。
    fn pretend() -> (Arc<Player>, mpsc::UnboundedReceiver<String>) {
        pretend_with(Arc::new(Two))
    }

    fn pretend_with(host: Arc<dyn Host>) -> (Arc<Player>, mpsc::UnboundedReceiver<String>) {
        let p = Player::new("沒有這個程式".into(), host, None, true);
        let (tx, rx) = mpsc::unbounded_channel();
        {
            let mut s = p.st();
            s.link = Some(Link { gen: s.gen, write: tx });
            (s.queue, s.index, s.live, s.on, s.idle) = (vec![1, 2, 3], 0, true, Some(10), false);
            s.entry.insert(10, 0);
        }
        (p, rx)
    }

    async fn answer(p: &Player, rx: &mut mpsc::UnboundedReceiver<String>, name: &str, data: Value, before: &[Value]) {
        let m: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        assert_eq!(m["command"][0], name, "{m}");
        let mut s = p.st();
        before.iter().for_each(|e| s.event(e, &mut After::default()));
        let tx = s.wait.remove(&m["request_id"].as_i64().unwrap()).unwrap();
        drop(s);
        let _ = tx.send(json!({"error": "success", "data": data}));
    }

    /// 預載下一首的回覆還沒處理到，輸出就壞了：mpv 自己換到下一首，畫面和佇列要留在原來那首。
    #[tokio::test]
    async fn a_late_preload_does_not_move_the_queue() {
        let (p, mut rx) = pretend();
        let me = p.clone();
        let job = tokio::spawn(async move { me.preload().await });
        answer(&p, &mut rx, "playlist-clear", Value::Null, &[]).await;
        let broke = [json!({"event": "end-file", "reason": "error", "file_error": NO_OUTPUT, "playlist_entry_id": 10}), json!({"event": "start-file", "playlist_entry_id": 11})];
        answer(&p, &mut rx, "loadfile", json!({"playlist_entry_id": 11}), &broke).await;
        job.await.unwrap().unwrap();
        let s = p.st();
        assert_eq!((s.index, s.hold.map(|h| h.id), s.next), (0, Some(1), None));
    }

    /// 正要預載下一首時輸出壞了：已經停住，就不能再把下一首交給 mpv。
    #[tokio::test]
    async fn a_break_before_the_preload_keeps_the_place() {
        let (p, mut rx) = pretend();
        let me = p.clone();
        let job = tokio::spawn(async move { me.preload().await });
        let broke = [json!({"event": "end-file", "reason": "error", "file_error": NO_OUTPUT, "playlist_entry_id": 10})];
        answer(&p, &mut rx, "playlist-clear", Value::Null, &broke).await;
        if let Ok(Some(m)) = timeout(Duration::from_millis(200), rx.recv()).await {
            let m: Value = serde_json::from_str(&m).unwrap();
            say_to(&p, json!({"event": "start-file", "playlist_entry_id": 11}));
            say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": 11}}));
        }
        job.await.unwrap().unwrap();
        let s = p.st();
        assert_eq!((s.index, s.idle, s.next, s.hold.map(|h| h.id)), (0, true, None, Some(1)));
    }

    /// 閒著時補上的一首馬上就壞：mpv 又閒下來，但因為和上次說的一樣，不會再通知。
    #[test]
    fn a_failure_while_idle_is_idle_again() {
        let (p, _rx) = pretend();
        let mut s = p.st();
        s.event(&json!({"event": "property-change", "name": "idle-active", "data": true}), &mut After::default());
        s.entry.insert(12, 2);
        s.event(&json!({"event": "start-file", "playlist_entry_id": 12}), &mut After::default());
        assert!(!s.idle);
        s.event(&json!({"event": "end-file", "reason": "error", "file_error": "loading failed", "playlist_entry_id": 12}), &mut After::default());
        assert!(s.idle && !s.live);
    }

    /// 從手機接手成暫停時播放核心剛好當掉：重開後不能自己出聲。
    #[tokio::test]
    async fn taking_over_paused_while_mpv_dies_stays_silent() {
        let (p, mut rx) = pretend();
        p.st().paused = false;
        let me = p.clone();
        let job = tokio::spawn(async move { me.take_over(vec![3], 0, 1.0, true, "off", false).await });
        rx.recv().await.unwrap();
        let gen = p.st().gen;
        p.lost(gen);
        assert!(job.await.unwrap().is_err());
        let s = p.st();
        assert_eq!((s.paused, s.hold.map(|h| (h.id, h.auto))), (true, Some((3, false))));
    }

    /// 輸出壞了而停住後，mpv 自己又載入下一首：停住的原因要留著。
    #[test]
    fn the_next_file_does_not_hide_why_it_stopped() {
        let (p, _rx) = pretend();
        let mut s = p.st();
        s.stay("輸出裝置無法使用", &mut After::default());
        s.event(&json!({"event": "file-loaded"}), &mut After::default());
        assert_eq!(s.error.as_deref(), Some("輸出裝置無法使用"));
    }

    /// 讀不到的歌連按兩次：mpv 閒著、開始、又閒著太快時不會再通知一次，也不能一直說在播。
    #[tokio::test]
    async fn a_song_that_fails_again_is_not_playing() {
        let (p, mut rx) = pretend();
        p.st().idle = true;
        let me = p.clone();
        let job = tokio::spawn(async move { me.goto(2).await });
        answer(&p, &mut rx, "set_property", Value::Null, &[]).await;
        answer(&p, &mut rx, "loadfile", json!({"playlist_entry_id": 11}), &[]).await;
        job.await.unwrap().unwrap();
        say_to(&p, json!({"event": "start-file", "playlist_entry_id": 11}));
        say_to(&p, json!({"event": "end-file", "reason": "error", "file_error": "loading failed", "playlist_entry_id": 11}));
        let s = p.state();
        assert_eq!((s["playing"].clone(), s["idle"].clone(), s["error"].clone()), (json!(false), json!(true), json!("檔案讀不到")));
    }

    /// 暫停中的歌讀不到而停下：電台補歌進來時不能自己出聲。
    #[test]
    fn a_failure_while_paused_does_not_start_the_radio() {
        for (paused, on) in [(true, false), (false, true)] {
            let (p, _rx) = pretend();
            {
                let mut s = p.st();
                (s.index, s.paused) = (2, paused);
            }
            say_to(&p, json!({"event": "end-file", "reason": "error", "file_error": "loading failed", "playlist_entry_id": 10}));
            assert_eq!(p.st().just_ended(), on);
        }
    }

    /// mpv 停下又馬上接著播，中間的 idle 不一定會通知；真的開始播就要顯示在播。
    #[test]
    fn starting_means_not_idle() {
        let (p, _rx) = pretend();
        let mut s = p.st();
        s.stay("x", &mut After::default());
        assert!(s.idle);
        (s.hold, s.live) = (None, true);
        s.entry.insert(12, 0);
        s.event(&json!({"event": "start-file", "playlist_entry_id": 12}), &mut After::default());
        assert!(!s.idle);
    }

    /// 還沒開始播，輸出裝置就打不開：接回來播完還是要算一次。
    #[tokio::test]
    async fn a_song_that_never_started_still_counts() {
        let (p, mut rx) = pretend();
        let me = p.clone();
        let job = tokio::spawn(async move { me.jump(1, false).await });
        answer(&p, &mut rx, "set_property", Value::Null, &[]).await;
        let broke = [json!({"event": "start-file", "playlist_entry_id": 11}), json!({"event": "end-file", "reason": "error", "file_error": NO_OUTPUT, "playlist_entry_id": 11})];
        answer(&p, &mut rx, "loadfile", json!({"playlist_entry_id": 11}), &broke).await;
        job.await.unwrap().unwrap();
        assert_eq!(p.st().hold.map(|h| (h.id, h.counted)), Some((2, false)));
        assert!(!p.counted());
    }

    /// 停在中間時，重建音樂庫換了歌的編號：記住的位置要跟著，才認得出是同一首。
    #[test]
    fn a_kept_place_follows_new_numbers() {
        let (p, _rx) = pretend();
        {
            let mut s = p.st();
            s.pos = 42.0;
            s.stay("x", &mut After::default());
        }
        p.renumber(&HashMap::from([(1, 101)]));
        assert_eq!(p.st().held().map(|h| (h.id, h.pos)), Some((101, 42.0)));
        assert_eq!((p.resume()["id"].as_i64(), p.resume()["pos"].as_f64()), (Some(101), Some(42.0)));
    }

    /// 更新後停在原位：這時拉進度、移到手機，用的都要是還原的位置與次數。
    #[tokio::test]
    async fn a_restored_place_can_be_moved() {
        let p = Player::new("沒有這個程式".into(), Arc::new(Two), None, true);
        p.restore(vec![1, 2], 1);
        p.resume_from(&json!({"id": 2, "pos": 30.0, "dur": 90.0, "counted": true}));
        assert!(p.counted());
        p.seek(50.0).await.unwrap();
        assert_eq!((p.position().0, p.st().left(1)), (50.0, (50.0, true)));
    }

    fn say_to(p: &Player, e: Value) {
        let gen = p.st().gen;
        p.message(e, gen);
    }

    /// 停下來之後拿掉目前這首：換到的那首從頭算，不能沿用前一首的位置。
    #[tokio::test]
    async fn removing_a_stopped_song_forgets_its_place() {
        let (p, _rx) = pretend();
        {
            let mut s = p.st();
            (s.pos, s.dur) = (42.0, 90.0);
            s.stay("x", &mut After::default());
        }
        p.remove(0).await.unwrap();
        assert_eq!((p.position(), p.state()["track"].clone(), p.state()["error"].clone()), ((0.0, 0.0), json!(2), Value::Null));
    }

    /// 睡眠定時播完這首停下來，再把這首拿掉：按播放要從下一首開始，不能跳過它。
    #[tokio::test]
    async fn removing_a_finished_song_does_not_skip_the_next() {
        let (p, mut rx) = pretend();
        p.st().sleep = Some(Sleep::Track);
        say_to(&p, json!({"event": "end-file", "reason": "eof", "playlist_entry_id": 10}));
        say_to(&p, json!({"event": "property-change", "name": "idle-active", "data": true}));
        let me = p.clone();
        let job = tokio::spawn(async move { me.remove(0).await?; me.toggle().await });
        answer(&p, &mut rx, "set_property", Value::Null, &[]).await;
        answer(&p, &mut rx, "loadfile", json!({"playlist_entry_id": 11}), &[]).await;
        job.await.unwrap().unwrap();
        assert_eq!(p.state()["track"], 2);
    }

    /// 停在中間接回來，拖回前面之後又停住：還是要發現，不能一直卡著。
    #[tokio::test]
    async fn going_back_after_a_resume_still_counts_as_playing() {
        let (p, mut rx) = pretend();
        {
            let mut s = p.st();
            (s.pos, s.base, s.tries) = (200.0, (200.0, false), 2);
        }
        let me = p.clone();
        let job = tokio::spawn(async move { me.seek(10.0).await });
        answer(&p, &mut rx, "seek", Value::Null, &[]).await;
        job.await.unwrap().unwrap();
        say_to(&p, json!({"event": "property-change", "name": "time-pos", "data": 16.0}));
        let s = p.st();
        assert!(s.pos > s.base.0 && s.tries == 0, "{:?}", s.base);
    }

    /// 剛播完、電台還在選歌時按暫停：選好之後不能自己接著播。
    #[tokio::test]
    async fn pausing_right_after_the_end_stays_silent() {
        let (p, _rx) = pretend();
        {
            let mut s = p.st();
            (s.index, s.paused) = (2, false);
            s.entry.insert(10, 2);
        }
        say_to(&p, json!({"event": "end-file", "reason": "eof", "playlist_entry_id": 10}));
        say_to(&p, json!({"event": "property-change", "name": "idle-active", "data": true}));
        p.set_playing(false).await.unwrap();
        assert!(!p.st().just_ended());
    }

    /// 前一首剛好播完時按了最後一首：遲到的「播完了」說的是前一首。
    #[tokio::test]
    async fn a_late_ending_belongs_to_the_song_before() {
        let (p, mut rx) = pretend();
        let me = p.clone();
        let job = tokio::spawn(async move { me.goto(2).await });
        answer(&p, &mut rx, "set_property", Value::Null, &[json!({"event": "end-file", "reason": "eof", "playlist_entry_id": 10})]).await;
        answer(&p, &mut rx, "loadfile", json!({"playlist_entry_id": 11}), &[]).await;
        job.await.unwrap().unwrap();
        say_to(&p, json!({"event": "start-file", "playlist_entry_id": 11}));
        let s = p.st();
        assert_eq!((s.index, s.live, s.finished), (2, true, false));
    }

    /// 最後一首馬上就打不開，比載入的回覆還早知道：不能一直說在播。
    #[tokio::test]
    async fn a_song_that_fails_at_once_is_not_playing() {
        let (p, mut rx) = pretend();
        let me = p.clone();
        let job = tokio::spawn(async move { me.goto(2).await });
        answer(&p, &mut rx, "set_property", Value::Null, &[]).await;
        let broke = [json!({"event": "start-file", "playlist_entry_id": 11}), json!({"event": "end-file", "reason": "error", "file_error": "loading failed", "playlist_entry_id": 11}),
            json!({"event": "property-change", "name": "idle-active", "data": true})];
        answer(&p, &mut rx, "loadfile", json!({"playlist_entry_id": 11}), &broke).await;
        job.await.unwrap().unwrap();
        let s = p.state();
        assert_eq!((s["idle"].clone(), s["index"].clone(), s["error"].clone()), (json!(true), json!(2), json!("檔案讀不到")));
    }

    /// 停著的時候目前這首的檔案不見了：只拿掉這一首，佇列其他的要留著。
    #[tokio::test]
    async fn losing_the_stopped_song_keeps_the_rest() {
        let p = Player::new("沒有這個程式".into(), Arc::new(Two), None, true);
        p.restore(vec![1, 2, 3], 1);
        p.resume_from(&json!({"id": 2, "pos": 30.0, "dur": 90.0, "counted": true}));
        p.prune(|i| i != 2).await.unwrap();
        assert_eq!((p.queue(), p.position()), ((vec![1, 3], 1), (0.0, 0.0)));
    }

    /// 按暫停時播放核心剛好當掉：不能過幾秒又自己接著播。
    #[tokio::test]
    async fn pausing_while_mpv_dies_stays_silent() {
        let (p, mut rx) = pretend();
        p.st().paused = false;
        let me = p.clone();
        let job = tokio::spawn(async move { me.set_playing(false).await });
        rx.recv().await.unwrap();
        let gen = p.st().gen;
        p.lost(gen);
        let _ = job.await.unwrap();
        let s = p.st();
        assert_eq!((s.paused, s.hold.map(|h| h.auto)), (true, Some(false)));
    }

    /// 剛好換歌時改了等化器：已經用舊設定載入的那首，也要換成新的。
    #[tokio::test]
    async fn a_new_filter_reaches_the_song_that_just_started() {
        struct Knob(AtomicBool);
        impl Host for Knob {
            fn lookup(&self, id: i64) -> Result<(String, String)> { Ok((format!("/{id}.flac"), "flac".into())) }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
            fn filter(&self, _: &str, _: Option<i64>, _: Option<&mut Level>) -> Option<String> { self.0.load(Ordering::SeqCst).then(|| "新".into()) }
        }
        let knob = Arc::new(Knob(AtomicBool::new(false)));
        let (p, mut rx) = pretend_with(knob.clone());
        {
            let mut s = p.st();
            s.next = Some(1);
            s.entry.insert(11, 1);
            s.made.insert(11, Made::default());
        }
        knob.0.store(true, Ordering::SeqCst);
        let me = p.clone();
        let job = tokio::spawn(async move { me.refilter().await });
        // 送出新濾鏡時 mpv 其實已經換到下一首，消息晚一步才到
        answer(&p, &mut rx, "af", Value::Null, &[]).await;
        let mut sent = vec!["af".to_string()];
        let mut eid = 11;
        while !job.is_finished() {
            let m = match timeout(Duration::from_millis(200), rx.recv()).await {
                Ok(Some(m)) => m,
                Ok(None) => panic!("連線斷了：{sent:?}"),
                Err(_) => continue,
            };
            let m: Value = serde_json::from_str(&m).unwrap();
            let name = m["command"][0].as_str().unwrap().to_string();
            if sent.len() == 1 {
                say_to(&p, json!({"event": "start-file", "playlist_entry_id": 11}));
            }
            eid += i64::from(name == "loadfile");
            sent.push(name);
            say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": eid}}));
        }
        job.await.unwrap().unwrap();
        assert_eq!((p.queue().1, p.filter()), (1, "新".into()), "{sent:?}");
    }

    /// 剛好換歌時改了後面的佇列：mpv 已經換到舊的下一首，不能一邊播它一邊說在播別首。
    #[tokio::test]
    async fn an_outdated_next_song_is_left_at_once() {
        for how in ["打亂", "移除", "復原"] {
            let (p, mut rx) = pretend();
            {
                let mut s = p.st();
                s.queue = (1..=9).collect();
                s.next = Some(1);
                s.entry.insert(11, 1);
                s.made.insert(11, Made::default());
            }
            let to = Shot { ids: vec![1, 5, 6], ..p.shot() };
            let me = p.clone();
            let job = tokio::spawn(async move {
                match how {
                    "打亂" => me.shuffle_rest().await,
                    "移除" => me.remove(1).await,
                    _ => me.back(&to, true).await,
                }
            });
            // 佇列已經改好，這時才聽到換歌
            let early = [json!({"event": "end-file", "reason": "eof", "playlist_entry_id": 10}), json!({"event": "start-file", "playlist_entry_id": 11})];
            answer(&p, &mut rx, "playlist-clear", Value::Null, &early).await;
            let (mut left, mut loaded) = (false, None);
            while let Ok(Some(m)) = timeout(Duration::from_millis(100), rx.recv()).await {
                let m: Value = serde_json::from_str(&m).unwrap();
                left |= m["command"][0] == "playlist-next";
                if m["command"][0] == "loadfile" {
                    loaded = m["command"][1].as_str().map(str::to_string);
                }
                say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": 12}}));
            }
            job.await.unwrap().unwrap();
            say_to(&p, json!({"event": "start-file", "playlist_entry_id": 12}));
            let (queue, at) = p.queue();
            assert_eq!((left, at, loaded), (true, 1, Some(format!("/{}.flac", queue[1]))), "{how}");
        }
    }

    /// 正要預載時換到網路播放機：等到輪到它就不能再交給 mpv，不然兩邊一起響。
    #[tokio::test]
    async fn a_waiting_preload_stops_when_the_output_is_far() {
        let (p, mut rx) = pretend();
        let one = p.load.lock().await;
        let me = p.clone();
        let job = tokio::spawn(async move { me.preload().await });
        sleep(Duration::from_millis(50)).await;
        p.st().far = far::Far::saved(&json!({"far": {"id": "lumin/x", "name": "x"}}));
        drop(one);
        assert!(timeout(Duration::from_millis(300), rx.recv()).await.is_err(), "不能再叫 mpv 做事");
        job.await.unwrap().unwrap();
    }

    /// 硬碟完全沒有回應（沒有人寫的管道，一打開就一直等）：按下去馬上交給 mpv，和原本的格式一樣；解不開的看音樂庫就知道。
    /// TAK 整軌的中間要先找位置：前一首很快就停，按別首馬上換。
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dead_disk_never_holds_the_buttons() {
        struct Dead(PathBuf, Option<&'static str>);
        impl Host for Dead {
            fn lookup(&self, id: i64) -> Result<(String, String)> {
                let ext = ["wma", "tta", "tak", "mpc", "aac", "mka", "flac"][id as usize % 10];
                Ok((self.0.join(format!("a.{ext}")).to_string_lossy().into_owned(), ext.into()))
            }
            // 十位數是 1 的是整軌後面的
            fn cut(&self, id: i64) -> Result<Option<Cut>> { Ok((id >= 10).then_some((1000.0, Some(1010.0)))) }
            fn barred(&self, _: &str) -> Option<&'static str> { self.1 }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
        }
        let dir = tempfile::tempdir().unwrap();
        crate::leap::home(dir.path());
        for e in ["wma", "tta", "tak", "mpc", "aac", "mka", "flac"] {
            assert!(std::process::Command::new("mkfifo").arg(dir.path().join(format!("a.{e}"))).status().unwrap().success());
        }
        // 離開時（失敗時也是）讓等著的結束，不然測試不會停；有的會再打開一次
        struct Doors(PathBuf);
        impl Drop for Doors {
            fn drop(&mut self) {
                let open = ["wma", "tta", "tak", "mpc", "aac", "mka"].map(|e| fs::OpenOptions::new().read(true).write(true).open(self.0.join(format!("a.{e}"))));
                std::thread::sleep(Duration::from_millis(300));
                drop(open);
            }
        }
        let _doors = Doors(dir.path().into());
        // 送出去的指令與過了多久；每一道都馬上回覆
        async fn listen(p: &Player, rx: &mut mpsc::UnboundedReceiver<String>, from: Instant, name: &str) -> (Value, Duration) {
            loop {
                let m: Value = serde_json::from_str(&timeout(Duration::from_secs(3), rx.recv()).await.expect("沒有送出來").unwrap()).unwrap();
                say_to(p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": 20}}));
                if m["command"][0] == name {
                    return (m["command"].clone(), from.elapsed());
                }
            }
        }
        for id in 0..7 {
            for why in [None, Some(crate::tags::REASONS[0])] {
                let (p, mut rx) = pretend_with(Arc::new(Dead(dir.path().into(), why)));
                let (me, t) = (p.clone(), Instant::now());
                let job = tokio::spawn(async move { me.play(vec![id], 0, false).await });
                let (c, took) = listen(&p, &mut rx, t, "loadfile").await;
                assert!(took < Duration::from_millis(200), "{id} {took:?}");
                assert_eq!(c[1] == NOWHERE, why.is_some() && id != 6, "{c}");
                let _ = job.await.unwrap();
            }
        }
        // 整軌後面的 TAK：先讓前一首停，再按別首馬上換
        let (p, mut rx) = pretend_with(Arc::new(Dead(dir.path().into(), None)));
        let (me, t) = (p.clone(), Instant::now());
        let first = tokio::spawn(async move { me.play(vec![12], 0, false).await });
        let (_, took) = listen(&p, &mut rx, t, "stop").await;
        assert!(took < Duration::from_millis(400), "前一首停下來 {took:?}");
        say_to(&p, json!({"event": "property-change", "name": "idle-active", "data": true}));
        assert_eq!(p.state()["idle"], false, "還在換歌，不是停了");
        sleep(Duration::from_millis(100)).await;
        // 音量與重複和換歌無關：馬上有反應，也不會讓它放棄
        let t = Instant::now();
        let (me, other) = (p.clone(), p.clone());
        let louder = tokio::spawn(async move { me.set_volume(30.0).await });
        assert_eq!(listen(&p, &mut rx, t, "set_property").await.0, json!(["set_property", "volume", 30.0]));
        louder.await.unwrap().unwrap();
        let again = tokio::spawn(async move { other.set_repeat("all").await });
        sleep(Duration::from_millis(50)).await;
        assert_eq!((p.state()["repeat"].clone(), p.state()["volume"].clone(), t.elapsed() < Duration::from_millis(300)), (json!("all"), json!(30.0), true));
        assert!(!first.is_finished() && rx.try_recv().is_err());
        let (me, t) = (p.clone(), Instant::now());
        let second = tokio::spawn(async move { me.play(vec![6], 0, false).await });
        loop {
            let (c, took) = listen(&p, &mut rx, t, "loadfile").await;
            assert!(took < Duration::from_millis(400), "換到別首 {took:?}");
            if c[2] == "replace" && c[1].as_str().unwrap().ends_with(".flac") {
                break;
            }
        }
        for job in [first, again, second] {
            job.await.unwrap().unwrap();
        }
        p.st().repeat = "off".into();
        // 預載下一首時也不能讓按鍵等
        {
            let mut s = p.st();
            (s.queue, s.index, s.live, s.on, s.idle, s.next) = (vec![6, 12], 0, true, Some(20), false, None);
        }
        let me = p.clone();
        let ahead = tokio::spawn(async move { me.preload().await });
        listen(&p, &mut rx, Instant::now(), "playlist-clear").await;
        sleep(Duration::from_millis(400)).await;
        assert!(!ahead.is_finished());
        let (me, t) = (p.clone(), Instant::now());
        let third = tokio::spawn(async move { me.goto(0).await });
        loop {
            let (c, took) = listen(&p, &mut rx, t, "loadfile").await;
            assert!(took < Duration::from_millis(400), "預載時按的 {took:?}");
            if c[2] == "replace" {
                break;
            }
        }
        ahead.await.unwrap().unwrap();
        third.await.unwrap().unwrap();
        // 停下來等、最後卻載入不了：已經沒有在播了，不能以為還在播
        let me = p.clone();
        let last = tokio::spawn(async move { me.play(vec![12], 0, false).await });
        listen(&p, &mut rx, Instant::now(), "stop").await;
        say_to(&p, json!({"event": "property-change", "name": "idle-active", "data": true}));
        drop(fs::OpenOptions::new().read(true).write(true).open(dir.path().join("a.tak")).unwrap());
        let m: Value = serde_json::from_str(&timeout(Duration::from_secs(3), rx.recv()).await.unwrap().unwrap()).unwrap();
        assert_eq!((&m["command"][0], p.state()["idle"].clone()), (&json!("loadfile"), json!(false)));
        say_to(&p, json!({"request_id": m["request_id"], "error": "invalid parameter"}));
        assert!(last.await.unwrap().is_err());
        assert_eq!((p.state()["idle"].clone(), p.state()["playing"].clone()), (json!(true), json!(false)));
    }

    /// 解不開的不是硬碟斷線：連續再多首都跳過，後面好的照播；整圈都解不開才停。理由只說一次。
    #[tokio::test]
    async fn locked_songs_do_not_use_up_the_patience() {
        struct Album(i64);
        impl Host for Album {
            fn lookup(&self, id: i64) -> Result<(String, String)> { Ok((format!("/{id}.wma"), "wma".into())) }
            fn barred(&self, path: &str) -> Option<&'static str> { (path != format!("/{}.wma", self.0)).then_some(crate::tags::REASONS[0]) }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
        }
        for (good, repeat, loads) in [(12, "off", 12), (0, "off", 12), (0, "all", 12), (0, "one", 1)] {
            let (p, mut rx) = pretend_with(Arc::new(Album(good)));
            p.st().repeat = repeat.into();
            let me = p.clone();
            tokio::spawn(async move { me.play((1..=12).collect(), 0, false).await });
            let (mut n, mut eid, mut said) = (0, 100, Vec::new());
            while let Ok(Some(m)) = timeout(Duration::from_millis(200), rx.recv()).await {
                let m: Value = serde_json::from_str(&m).unwrap();
                let load = m["command"][0] == "loadfile";
                eid += i64::from(load);
                say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": eid}}));
                if load {
                    n += 1;
                    assert!(n < 40, "停不下來");
                    // 等它記好編號
                    sleep(Duration::from_millis(5)).await;
                    say_to(&p, json!({"event": "start-file", "playlist_entry_id": eid}));
                    if m["command"][1] == NOWHERE {
                        say_to(&p, json!({"event": "end-file", "reason": "error", "file_error": "loading failed", "playlist_entry_id": eid}));
                    }
                    let e = p.st().error.clone();
                    if e.is_some() && said.last() != Some(&e) {
                        said.push(e);
                    }
                }
            }
            assert_eq!((n, said), (loads, vec![Some(crate::tags::REASONS[0].to_string())]), "{good} {repeat}");
            let s = p.st();
            assert_eq!((s.live, s.fails, s.index), (good != 0, 0, if repeat == "one" { 0 } else { 11 }), "{good} {repeat}");
        }
    }

    /// 前面是解不開的：它會自己換到下一首，停在那裡就永遠退不過去，所以再往前找。原本的格式照舊。
    #[tokio::test]
    async fn going_back_passes_locked_songs() {
        // 1 和 4 放得出來
        struct Mixed(&'static str);
        impl Host for Mixed {
            fn lookup(&self, id: i64) -> Result<(String, String)> { Ok((format!("/{id}.{}", self.0), self.0.into())) }
            fn barred(&self, path: &str) -> Option<&'static str> { (path.starts_with("/2") || path.starts_with("/3")).then_some(crate::tags::REASONS[0]) }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
        }
        for (ext, queue, from, to) in [("wma", vec![1, 2, 3, 4], 3, 0), ("wma", vec![1, 4, 2, 4], 3, 1), ("wma", vec![2, 3, 4], 2, 0), ("wma", vec![1, 4], 1, 0), ("flac", vec![1, 2, 3, 4], 3, 2)] {
            let (p, mut rx) = pretend_with(Arc::new(Mixed(ext)));
            {
                let mut s = p.st();
                (s.queue, s.index) = (queue.clone(), from);
            }
            let me = p.clone();
            let job = tokio::spawn(async move { me.prev().await });
            answer(&p, &mut rx, "set_property", Value::Null, &[]).await;
            answer(&p, &mut rx, "loadfile", json!({"playlist_entry_id": 50}), &[]).await;
            job.await.unwrap().unwrap();
            assert_eq!(p.queue().1, to, "{ext} {queue:?}");
        }
    }

    /// 送給 mpv 的每一道指令：原本的十二種格式一個字都不變，後來加的才多帶跳轉要的設定。
    #[tokio::test]
    async fn only_newer_kinds_carry_seek_options() {
        struct Kind(&'static str);
        impl Host for Kind {
            fn lookup(&self, id: i64) -> Result<(String, String)> { Ok((format!("/沒有/{id}.{}", self.0), self.0.into())) }
            fn cut(&self, id: i64) -> Result<Option<Cut>> { Ok((id == 2).then_some((20.0, Some(40.0)))) }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
        }
        let dsd = json!({"af": "", "audio-samplerate": "176400", "audio-swresample-o": "", "audio-resample-cutoff": "0"});
        let plain = json!({"af": ""});
        // 啟動時的四個參數和 0.11 相同；放寬的只跟著後來加的那幾種
        const CODECS: &str = "flac,alac,aac,mp3float,mp3,mp2float,mp2,mp1float,mp1,vorbis,opus,libopus,ape,wavpack,ac3,eac3,dca,dst,dsd_lsbf,dsd_msbf,dsd_lsbf_planar,dsd_msbf_planar,pcm_u8,pcm_s8,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be,pcm_f64le,pcm_f64be,pcm_alaw,pcm_mulaw,adpcm_ms,adpcm_ima_wav,adpcm_ima_qt]";
        const FORMATS: &str = "flac,wav,w64,dsf,iff,mov,mp3,ogg,aiff,ape,wv]";
        let old = ["--access-references=no".to_string(), "--demuxer=lavf".into(), format!("--demuxer-lavf-o=protocol_whitelist=[file],format_whitelist=[{FORMATS},codec_whitelist=[{CODECS}"), format!("--ad-lavc-o=codec_whitelist=[{CODECS}")];
        assert!(SAFE_OPEN == old && safe_open("flac") == old && safe_open("dff") == old);
        let codecs = format!("codec_whitelist=[tak,tta,mpc7,mpc8,wmav1,wmav2,wmapro,wmalossless,wmavoice,truehd,mlp,{CODECS}");
        let formats = format!("protocol_whitelist=[file],format_whitelist=[tak,tta,asf,mpc,mpc8,aac,matroska,{FORMATS},{codecs}");
        assert_eq!(safe_open("mka"), [old[0].clone(), old[1].clone(), format!("--demuxer-lavf-o={formats}"), format!("--ad-lavc-o={codecs}")]);
        let wide = json!({"af": "", "demuxer-lavf-o": formats, "ad-lavc-o": codecs});
        let big = |v: Value| { let mut v = v; v["stream-buffer-size"] = json!("1MiB"); v };
        let more = |v: &Value, at: &str, ahead: Option<&str>| {
            let mut v = v.clone();
            v["start"] = json!(at);
            if let Some(a) = ahead {
                v["hr-seek-demuxer-offset"] = json!(a);
            }
            v
        };
        for ext in ["flac", "wav", "dsf", "dff", "m4a", "mp3", "ogg", "opus", "aif", "aiff", "ape", "wv", "tta", "mka", "tak", "aac", "wma", "mpc"] {
            let base = match ext { "dsf" | "dff" => dsd.clone(), "tak" | "aac" | "mpc" => big(wide.clone()), "tta" | "wma" | "mka" => wide.clone(), _ => plain.clone() };
            // 提早多少：從第 5 秒、第 20 秒、整軌的第 25 秒
            let ahead = match ext { "mpc" => [Some("5.000"), Some("3.000")], "wma" => [Some("0.500"); 2], "aac" => [Some("0.100"); 2], _ => [None; 2] };
            for (id, pos, want) in [(1, 0.0, base.clone()), (1, 5.0, more(&base, "5.000000000", ahead[0])),
                                    (2, 0.0, more(&base, "20.000000000", ahead[1])), (2, 5.0, more(&base, "25.000000000", ahead[1]))] {
                let (p, mut rx) = pretend_with(Arc::new(Kind(ext)));
                let me = p.clone();
                let job = tokio::spawn(async move { me.take_over(vec![id], 0, pos, false, "off", false).await });
                let mut load = Value::Null;
                while load.is_null() {
                    let m: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
                    if m["command"][0] == "loadfile" {
                        load = m["command"].clone();
                    }
                    say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": 20}}));
                }
                job.await.unwrap().unwrap();
                let mut want = want;
                if id == 2 {
                    want["end"] = json!("40.000000000");
                }
                assert_eq!(load, json!(["loadfile", format!("/沒有/{id}.{ext}"), "replace", -1, want]), "{ext} {id} {pos}");
            }
            // 拉進度
            let (p, mut rx) = pretend_with(Arc::new(Kind(ext)));
            {
                let mut s = p.st();
                (s.idle, s.live, s.paused, s.on) = (false, true, false, Some(1));
            }
            let me = p.clone();
            let job = tokio::spawn(async move { me.seek(30.0).await });
            let mut sent = Vec::new();
            while sent.last().is_none_or(|c: &Value| c[0] != "seek") {
                let m: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
                sent.push(m["command"].clone());
                say_to(&p, json!({"request_id": m["request_id"], "error": "success"}));
            }
            job.await.unwrap().unwrap();
            let mut want = vec![json!(["seek", 30.0, "absolute+exact"])];
            if let Some(t) = match ext { "mpc" => Some(3.0), "wma" => Some(0.5), "aac" => Some(0.1), _ => None } {
                want.insert(0, json!(["set_property", "file-local-options/hr-seek-demuxer-offset", t]));
            }
            assert_eq!(sent, want, "{ext}");
            // 讀到之前算在等，不算停住
            assert_eq!(p.starving(), matches!(ext, "tak" | "aac" | "mpc"), "{ext}");
        }
    }

    /// 放不出來、下一首卻已經接上去的：先停下來看標籤，看完才決定，中間不載入別首。
    #[tokio::test]
    async fn an_odd_file_is_looked_at_before_the_next_song() {
        struct Dir(PathBuf, &'static str);
        impl Host for Dir {
            fn lookup(&self, id: i64) -> Result<(String, String)> {
                let ext = if id == 1 { self.1 } else { "flac" };
                Ok((self.0.join(format!("{id}.{ext}")).to_string_lossy().into_owned(), ext.into()))
            }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
        }
        let dir = tempfile::tempdir().unwrap();
        let tag = [b"ID3\x04\0\0\0\0\0\x14", &[0; 20][..]].concat();
        let (tagged, bare, junk) = ([&tag.repeat(2)[..], b"fLaC"].concat(), b"fLaC".to_vec(), vec![7; 500]);
        let (skip, plain, pass) = (["stop", "set_property", "replace slice://60@/1.flac"], ["stop", "set_property", "replace /1.flac"], ["stop", "playlist-clear", "append-play /2.flac"]);
        // mpv 怎麼說、檔案、上次從第幾個位元組開始、之後的指令、畫面說什麼、算不算連續失敗
        for (n, (why, ext, body, front, want, error, fails)) in [
            (ODD, "flac", &tagged, 0, skip, None, 0),
            // 封面很大時它會猜成 MP3，然後說裡面沒有聲音
            (SILENT, "flac", &tagged, 0, skip, None, 0),
            (ODD, "flac", &bare, 0, pass, Some(UNKNOWN), 1),
            (SILENT, "flac", &bare, 0, pass, Some("檔案裡沒有聲音"), 1),
            // 跳過標籤也放不出來；標籤拿掉之後要從頭
            (ODD, "flac", &tagged, 60, pass, Some(UNKNOWN), 1),
            (ODD, "flac", &bare, 60, plain, None, 0),
            // 掃描之後換成看不懂的：和版權鎖一樣直接跳過
            (ODD, "tak", &junk, 0, pass, None, 0),
        ].into_iter().enumerate() {
            let file = dir.path().join(format!("1.{ext}"));
            fs::write(&file, body).unwrap();
            let (p, mut rx) = pretend_with(Arc::new(Dir(dir.path().into(), ext)));
            // 第一首剛開始就說放不出來，已經載入的第二首跟著開始
            {
                let mut s = p.st();
                s.paused = false;
                s.entry.insert(11, 1);
                s.next = Some(1);
                s.made.insert(10, Made { filter: String::new(), level: None, from: (0.0, false), length: None, locked: None, front });
                if front > 0 {
                    s.tried.insert(1);
                    s.fronts.insert(file.to_string_lossy().into_owned(), front);
                }
            }
            say_to(&p, json!({"event": "end-file", "reason": "error", "file_error": why, "playlist_entry_id": 10}));
            say_to(&p, json!({"event": "start-file", "playlist_entry_id": 11}));
            assert_eq!((p.queue().1, p.st().error.clone()), (0, None), "{n} 還沒決定");
            let (mut sent, mut eid) = (Vec::new(), 11);
            while let Ok(Some(m)) = timeout(Duration::from_millis(300), rx.recv()).await {
                let m: Value = serde_json::from_str(&m).unwrap();
                let c = &m["command"];
                sent.push(if c[0] == "loadfile" { format!("{} {}", c[2].as_str().unwrap(), c[1].as_str().unwrap().replace(&*dir.path().to_string_lossy(), "").replace('\\', "/")) } else { c[0].as_str().unwrap().to_string() });
                assert!(sent.len() < 9, "{n} {sent:?}");
                eid += i64::from(c[0] == "loadfile");
                if m["request_id"].is_i64() {
                    say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": eid}}));
                }
            }
            let s = p.st();
            assert_eq!((sent, s.error.as_deref(), s.fails, s.why.is_some()), (want.map(String::from).to_vec(), error, fails, ext == "tak"), "{n}");
        }
    }

    /// 歌還沒載入好就拉：設得進去、跳得準的時候才送，提早量每次都要重設。
    #[tokio::test]
    async fn a_drag_while_loading_still_lands() {
        struct Kind(&'static str);
        impl Host for Kind {
            fn lookup(&self, id: i64) -> Result<(String, String)> { Ok((format!("/沒有/{id}.{}", self.0), self.0.into())) }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
        }
        for (ext, ahead) in [("mpc", Some(3.0)), ("wma", Some(0.5)), ("aac", Some(0.1)), ("flac", None)] {
            let (p, mut rx) = pretend_with(Arc::new(Kind(ext)));
            {
                let mut s = p.st();
                (s.on, s.paused) = (None, false);
            }
            let me = p.clone();
            let job = tokio::spawn(async move { me.seek(30.0).await });
            if ahead.is_some() {
                assert!(timeout(Duration::from_millis(150), rx.recv()).await.is_err(), "{ext}：還沒載入好");
            }
            p.st().on = Some(10);
            let mut sent = Vec::new();
            // 第一次不收，再送一次時兩個都要重來
            for ok in [false, true] {
                loop {
                    let m: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
                    let seek = m["command"][0] == "seek";
                    sent.push(m["command"].clone());
                    say_to(&p, json!({"request_id": m["request_id"], "error": if ok || !seek { "success" } else { "error running command" }}));
                    if seek {
                        break;
                    }
                }
            }
            job.await.unwrap().unwrap();
            let one: Vec<Value> = ahead.map(|t| json!(["set_property", "file-local-options/hr-seek-demuxer-offset", t])).into_iter().chain([json!(["seek", 30.0, "absolute+exact"])]).collect();
            assert_eq!(sent, [one.clone(), one].concat(), "{ext}");
        }
        // 獨占時讓出裝置，回到停下來的地方也一樣
        let (p, mut rx) = pretend_with(Arc::new(Kind("mpc")));
        {
            let mut s = p.st();
            (s.paused, s.exclusive, s.still) = (true, true, Instant::now().checked_sub(REST * 2));
        }
        let me = p.clone();
        let job = tokio::spawn(async move { me.let_go().await });
        let mut sent = Vec::new();
        while !job.is_finished() {
            let Ok(Some(m)) = timeout(Duration::from_millis(200), rx.recv()).await else { continue };
            let m: Value = serde_json::from_str(&m).unwrap();
            sent.push(m["command"].clone());
            say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": 100.0}));
        }
        assert_eq!(sent[sent.len() - 2..], [json!(["set_property", "file-local-options/hr-seek-demuxer-offset", 3.0]), json!(["seek", 100.0, "absolute+exact"])], "{sent:?}");
    }

    /// 換到 TAK 整軌的中間、還在找位置時：前一首遲到的進度不能算在新的這首上（按上一首、復原、當掉後接回來都看它）。
    /// 這時播放核心當掉而沒有載入成功，之後重開的閒著就是閒著。
    #[cfg(unix)]
    #[tokio::test]
    async fn the_song_before_leaves_nothing_while_waiting() {
        struct Dead(PathBuf);
        impl Host for Dead {
            fn lookup(&self, _: i64) -> Result<(String, String)> { Ok((self.0.join("a.tak").to_string_lossy().into_owned(), "tak".into())) }
            fn cut(&self, _: i64) -> Result<Option<Cut>> { Ok(Some((1000.0, Some(1010.0)))) }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
        }
        let dir = tempfile::tempdir().unwrap();
        crate::leap::home(dir.path());
        assert!(std::process::Command::new("mkfifo").arg(dir.path().join("a.tak")).status().unwrap().success());
        // 沒有人寫的管道，一打開就一直等；離開時（失敗時也是）讓等著的結束
        struct Door(PathBuf);
        impl Drop for Door {
            fn drop(&mut self) { drop(fs::OpenOptions::new().read(true).write(true).open(&self.0)); }
        }
        let _door = Door(dir.path().join("a.tak"));
        let (p, mut rx) = pretend_with(Arc::new(Dead(dir.path().into())));
        let me = p.clone();
        let job = tokio::spawn(async move { me.goto(1).await });
        answer(&p, &mut rx, "set_property", Value::Null, &[]).await;
        say_to(&p, json!({"event": "property-change", "name": "time-pos", "data": 200.0}));
        answer(&p, &mut rx, "stop", Value::Null, &[json!({"event": "property-change", "name": "idle-active", "data": true})]).await;
        assert_eq!((p.queue().1, p.position().0, p.state()["idle"].clone()), (1, 0.0, json!(false)));
        let gen = p.st().gen;
        p.lost(gen);
        assert_eq!(p.st().hold.map(|h| h.pos), Some(0.0));
        // 按清空：不再等，載入失敗
        let me = p.clone();
        let clear = tokio::spawn(async move { me.clear().await });
        assert!(job.await.unwrap().is_err());
        clear.await.unwrap().unwrap();
        // 播放核心重開後會先說自己閒著
        {
            let mut s = p.st();
            let (tx, _rx) = mpsc::unbounded_channel();
            (s.link, s.paused) = (Some(Link { gen, write: tx }), false);
        }
        say_to(&p, json!({"event": "property-change", "name": "idle-active", "data": true}));
        assert_eq!((p.state()["idle"].clone(), p.playing()), (json!(true), false));
    }

    /// 播完這張就停：裡面有解不開的，跳過之後同一張的還是要播；後面換了一張才停。
    #[tokio::test]
    async fn sleeping_after_the_album_skips_locked_songs() {
        // 1 到 4 同一張，2、3 解不開
        struct Album;
        impl Host for Album {
            fn lookup(&self, id: i64) -> Result<(String, String)> { Ok((format!("/{id}.wma"), "wma".into())) }
            fn barred(&self, path: &str) -> Option<&'static str> { ["/2.wma", "/3.wma", "/9.wma"].contains(&path).then_some(crate::tags::REASONS[0]) }
            fn album(&self, id: i64) -> Option<i64> { Some(i64::from(id > 4)) }
            fn changed(&self, _: bool) {}
            fn played(&self, _: i64) {}
        }
        for (queue, at) in [(vec![1, 2, 3, 4, 5], 3), (vec![1, 2, 3, 5], 2)] {
            let (p, mut rx) = pretend_with(Arc::new(Album));
            {
                let mut s = p.st();
                (s.queue, s.sleep, s.paused) = (queue, Some(Sleep::Album), false);
            }
            let (mut eid, mut on) = (100, 10);
            let me = p.clone();
            tokio::spawn(async move { me.preload().await });
            while let Ok(Some(m)) = timeout(Duration::from_millis(200), rx.recv()).await {
                let m: Value = serde_json::from_str(&m).unwrap();
                let load = m["command"][0] == "loadfile";
                eid += i64::from(load);
                say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": eid}}));
                if load {
                    sleep(Duration::from_millis(5)).await;
                    if on == 10 {
                        say_to(&p, json!({"event": "end-file", "reason": "eof", "playlist_entry_id": 10}));
                    }
                    on = eid;
                    say_to(&p, json!({"event": "start-file", "playlist_entry_id": eid}));
                    if m["command"][1] == NOWHERE {
                        say_to(&p, json!({"event": "end-file", "reason": "error", "file_error": "loading failed", "playlist_entry_id": eid}));
                    }
                }
            }
            say_to(&p, json!({"event": "end-file", "reason": "eof", "playlist_entry_id": on}));
            sleep(Duration::from_millis(50)).await;
            let s = p.st();
            assert_eq!((s.index, s.live, s.sleep), (at, false, None));
        }
    }

    /// 解不開的和讀不到的混在一起，因為讀不到而停下：要說讀不到。
    #[test]
    fn a_lost_disk_is_not_blamed_on_locks() {
        let (p, _rx) = pretend();
        let mut s = p.st();
        (s.why, s.fails, s.skipped) = (Some(crate::tags::REASONS[0]), 4, 1);
        s.event(&json!({"event": "end-file", "reason": "error", "file_error": "loading failed", "playlist_entry_id": 10}), &mut After::default());
        assert_eq!((s.live, s.error.as_deref()), (false, Some("檔案讀不到")));
    }

    /// 看標籤的時候設了「播完這首就停」，這首剛好是第五首放不出來的：停下來，不補第六首。
    #[tokio::test]
    async fn the_sixth_try_respects_the_sleep_timer() {
        for (sleep, live) in [(None, true), (Some(Sleep::Track), false)] {
            let (p, mut rx) = pretend();
            {
                let mut s = p.st();
                (s.fails, s.sleep, s.paused) = (4, sleep, false);
            }
            let spot = { let s = p.st(); (s.turn, 0, 1, (0.0, false)) };
            let me = p.clone();
            tokio::spawn(async move { me.past_the_tags((spot, 0, ODD)).await });
            let mut loads = 0;
            while let Ok(Some(m)) = timeout(Duration::from_millis(200), rx.recv()).await {
                let m: Value = serde_json::from_str(&m).unwrap();
                loads += i32::from(m["command"][0] == "loadfile");
                say_to(&p, json!({"request_id": m["request_id"], "error": "success", "data": {"playlist_entry_id": 50}}));
            }
            assert_eq!((p.st().live, loads), (live, i32::from(live)));
        }
    }
}
