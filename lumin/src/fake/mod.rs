//! 模擬的 LUMIN：說 OpenHome、真的去拿音檔、會照倍率走時間，還能隨時出各種毛病。
//! 只給測試與 `fake-lumin` 用（`fake` 這個 feature）。
//!
//! 每一台有自己的執行緒與隨機埠，一個程序裡可以開很多台；放手（drop）就關掉。
//!
//! ```no_run
//! # async fn t() -> std::io::Result<()> {
//! use lumin::fake::{Config, Fake, Halt};
//! let fake = Fake::start(Config { speed: 100.0, ..Config::default() })?;
//! let player = fake.player().await.unwrap();
//! fake.faults(|f| f.halt = Some(Halt::End)); // 之後每一首播完都停住
//! assert_eq!(fake.count("SetVolume"), 0);
//! # Ok(()) }
//! ```
//!
//! 真的 U2 像哪一種不知道，所以有兩種脾氣（[`Like`]），用到播放機的測試兩種都要過：
//! 預設照 upmpdcli 1.10.2 實際操作的樣子（`tests/same.rs` 對兩邊跑同一份檢查），
//! 另一種照 OpenHome 自己的播放機 ohPipeline 的原始碼。

mod deck;
mod talk;
mod web;

pub use deck::{Fetch, Played};
pub use web::{wav, Files, Served};

use crate::remote::Key;
use crate::ssdp::Search;
use crate::{Device, Player, Transport};
use deck::{Deck, View};
use std::collections::VecDeque;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::Notify;
use web::{lock, Thread};

/// 開起來時決定的
#[derive(Debug, Clone)]
pub struct Config {
    pub name: String,
    pub maker: String,
    pub model: String,
    pub ip: Ipv4Addr,
    /// 0 是隨機
    pub port: u16,
    /// 時間走多快；1 是即時
    pub speed: f64,
    /// 有沒有 Volume 服務（LUMIN 可以設成固定輸出）
    pub volume: bool,
    pub volume_max: u32,
    pub tracks_max: u32,
    /// 現在這首拿完就先拿下一首
    pub prefetch: bool,
    /// 最多比播到的地方多拿幾個位元組；`None` 是能拿多快就多快
    pub buffer: Option<u64>,
    /// 收到的位元組留著給測試比對；放很久的時候關掉
    pub keep: bool,
    pub like: Like,
    /// 清單播完之後的樣子；`None` 照 `like`
    pub end: Option<Halt>,
    /// 問到的狀態與清單慢多久。upmpdcli 大約一秒看一次 mpd，所以剛叫它做的事，
    /// 最多一秒內問到的還是舊的
    pub lag: Duration,
    /// 開機就在待機
    pub standby: bool,
    /// 開機在哪個來源：0 清單、1 收音機、2 類比輸入
    pub source: usize,
    /// 回答用 chunked（ohNet 的播放機這樣）
    pub chunked: bool,
    /// 回應 SSDP：`None` 不回、`Some(0)` 隨機埠單播（配 [`Fake::search`]）、`Some(1900)` 真的多播
    pub ssdp: Option<u16>,
    /// UDP 指令的埠，0 是隨機
    pub remote: u16,
    /// 自己報的編號；`None` 是隨機。冒充別台時給一樣的
    pub udn: Option<String>,
    /// 從哪個位址去拿檔；`None` 是自己的。給別的位址，只認播放機位址的就不給，像被防火牆擋住
    pub from: Option<Ipv4Addr>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            name: "模擬 LUMIN".into(),
            maker: "LUMIN".into(),
            model: "U2".into(),
            ip: Ipv4Addr::LOCALHOST,
            port: 0,
            speed: 1.0,
            volume: true,
            volume_max: 100,
            tracks_max: 1000,
            prefetch: true,
            buffer: None,
            keep: true,
            like: Like::Upmpdcli,
            end: None,
            lag: Duration::ZERO,
            standby: false,
            source: 0,
            chunked: true,
            ssdp: Some(0),
            remote: 0,
            udn: None,
            from: None,
        }
    }
}

/// 像哪一種播放機。差在：
///
/// | | `Upmpdcli` | `OpenHome` |
/// |---|---|---|
/// | 清單播完、最後一首按下一首 | 沒有編號 | 編號回到第一首 |
/// | 刪掉正在播的 | 停了 | 接著播下一首 |
/// | 在播的時候又 `Play` | 沒事 | 這一首從頭播 |
/// | 暫停時跳秒數 | 還是暫停 | 開始播 |
/// | 停著時按上下首 | 錯誤 | 換過去播 |
/// | 在空的清單放第一首 | 還是沒有編號 | 編號就是那一首 |
/// | 插在沒有的編號後面 | 放到最後 | 錯誤 800 |
/// | DIDL 的網址和 `Uri` 不同 | 錯誤（它開 `checkcontentformat` 時） | 不管 |
/// | 錯誤編號 | 都是 501 | 800、801、803、811 |
/// | 音量超過上限 | 算上限 | 錯誤 811 |
/// | 靜音時的音量 | 0 | 原本的 |
/// | 播著的時候下一首拿不到 | 播完這首就停住（編號是這首，真的偶爾沒有） | 跳過 |
/// | 換來源再回來 | 整份清單重新編號，本來在播就接著播 | 不變，停著 |
/// | 在別的來源時問 `Id` | 錯誤 409 | 照回 |
/// | `IdArrayChanged` | 反過來（它的程式寫錯） | 對的 |
/// | 待機中 `Play` | 照播，還是待機 | 自己醒來 |
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Like {
    #[default]
    Upmpdcli,
    OpenHome,
}

impl Like {
    pub const ALL: [Like; 2] = [Like::Upmpdcli, Like::OpenHome];

    fn end(self) -> Halt {
        match self {
            Like::Upmpdcli => Halt::Blank,
            Like::OpenHome => Halt::First,
        }
    }
}

/// 停下來之後，`Id` 和秒數是什麼樣子
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    /// 編號是播完的那首，停在它的結尾
    End,
    /// 編號是播完的那首，回到 0 秒
    Start,
    /// 編號是下一首，0 秒
    Next,
    /// 編號回到第一首，0 秒（OpenHome 自己的）
    First,
    /// 沒有編號，0 秒（upmpdcli）
    Blank,
}

/// 待機中叫它播會怎樣
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Asleep {
    /// 照播
    #[default]
    Plays,
    /// 說好，但沒有聲音
    Silent,
    /// 回錯誤
    Fails,
}

/// 隨時可以換的毛病，全部預設是沒有。用 [`Fake::faults`]
#[derive(Debug, Clone, Default)]
pub struct Faults {
    /// 播完一首就停，停成這個樣子
    pub halt: Option<Halt>,
    /// 每個動作慢多久才回
    pub slow: Duration,
    /// 換掉 `TracksMax`；已經放進去的不會少
    pub tracks_max: Option<u32>,
    /// 這些格式（`audio/flac` 這種，看 DIDL 寫的）插入時回錯誤
    pub reject: Vec<String>,
    pub asleep: Asleep,
    /// `SetStandby` 說好但沒有動，只聽 UDP 指令
    pub deaf: bool,
    /// 接下來幾個動作做了但不回答，直接斷線
    pub lost: u32,
}

/// 收到的一個動作。UDP 指令的 `service` 是 `remote`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub service: String,
    pub action: String,
    pub args: Vec<(String, String)>,
}

/// 現在的樣子
#[derive(Debug, Clone, PartialEq)]
pub struct Now {
    pub transport: Transport,
    pub id: Option<u32>,
    pub uri: String,
    pub title: String,
    pub seconds: f64,
    pub ids: Vec<u32>,
    pub volume: u32,
    pub mute: bool,
    pub standby: bool,
    pub source: usize,
    pub repeat: bool,
    pub shuffle: bool,
}

struct State {
    cfg: Config,
    faults: Faults,
    deck: Deck,
    /// 一段時間以來的樣子，`lag` 用
    past: VecDeque<(Instant, (View, u32, bool))>,
    /// 換到別的來源時本來在播
    resume: bool,
    calls: Vec<Call>,
    /// 剛收到、還沒做的也算
    came: Vec<String>,
    volume: u32,
    mute: bool,
    standby: bool,
    source: usize,
    /// 到什麼時候才回來
    down: Option<Instant>,
}

struct Shared {
    state: Mutex<State>,
    udn: String,
    /// 現在的埠；重開後可能不同
    port: Mutex<u16>,
    /// `refuse` 之後真的關上了沒
    shut: AtomicBool,
    wake: Notify,
}

pub struct Fake {
    shared: Arc<Shared>,
    ssdp: u16,
    remote: u16,
    _thread: Thread,
}

impl Fake {
    /// 開一台。回來的時候已經可以連
    pub fn start(cfg: Config) -> io::Result<Fake> {
        let r = || fastrand::u32(..);
        let shared = Arc::new(Shared {
            udn: cfg.udn.clone().unwrap_or_else(|| format!("uuid:4c494d49-{:04x}-4{:03x}-8{:03x}-{:08x}{:04x}", r() as u16, r() & 0xfff, r() & 0xfff, r(), r() as u16)),
            port: Mutex::new(cfg.port),
            shut: AtomicBool::new(false),
            wake: Notify::new(),
            state: Mutex::new(State {
                faults: Faults::default(),
                deck: Deck::new(cfg.like),
                past: VecDeque::new(),
                resume: false,
                calls: Vec::new(),
                came: Vec::new(),
                volume: cfg.volume_max / 2,
                mute: false,
                standby: cfg.standby,
                source: cfg.source,
                down: None,
                cfg: cfg.clone(),
            }),
        });
        let mine = shared.clone();
        let (_thread, (ssdp, remote)) = Thread::start(move |ready| async move {
            let open = async {
                let tcp = TcpListener::bind(SocketAddrV4::new(cfg.ip, cfg.port)).await?;
                let udp = UdpSocket::bind(SocketAddrV4::new(cfg.ip, cfg.remote)).await?;
                let ssdp = match cfg.ssdp {
                    Some(p) => Some(talk::ssdp_socket(cfg.ip, p)?),
                    None => None,
                };
                *lock(&mine.port) = tcp.local_addr()?.port();
                Ok::<_, io::Error>((tcp, udp, ssdp))
            };
            let (tcp, udp, ssdp) = match open.await {
                Ok(o) => o,
                Err(e) => return drop(ready.send(Err(e))),
            };
            let port = |s: &UdpSocket| s.local_addr().map_or(0, |a| a.port());
            let _ = ready.send(Ok((ssdp.as_ref().map_or(0, port), port(&udp))));
            tokio::join!(clock(&mine), talk::control(&mine, tcp), talk::remote(&mine, udp), async {
                if let Some(s) = ssdp {
                    talk::ssdp(&mine, s).await;
                }
            });
        })?;
        Ok(Fake { shared, ssdp, remote, _thread })
    }

    /// 描述檔的網址。重開換埠之後會變
    pub fn url(&self) -> String {
        self.shared.url()
    }

    pub fn udn(&self) -> &str {
        &self.shared.udn
    }

    /// 可以直接說話的 [`Player`]，UDP 指令的埠也設好了
    pub async fn player(&self) -> crate::Result<Player> {
        let url = crate::http::Url::parse(&self.url()).ok_or(crate::Error::Bad("網址"))?;
        let d = Device::open(&url, Duration::from_secs(5)).await?;
        Ok(Player { remote: self.remote, ..Player::new(d) })
    }

    /// UDP 指令的埠
    pub fn remote(&self) -> u16 {
        self.remote
    }

    /// 找得到這一台的 [`Search`]（`ssdp: Some(0)` 時不用真的多播）
    pub fn search(&self) -> Search {
        let ip = lock(&self.shared.state).cfg.ip;
        Search { wait: Duration::from_millis(600), read: Duration::from_secs(5), to: SocketAddrV4::new(ip, self.ssdp), from: vec![ip] }
    }

    // ---------- 出毛病 ----------

    /// 改毛病，馬上有效
    pub fn faults(&self, f: impl FnOnce(&mut Faults)) {
        f(&mut lock(&self.shared.state).faults);
    }

    /// 改設定（倍率、音量上限……），馬上有效；位址、埠與名字除外
    pub fn config(&self, f: impl FnOnce(&mut Config)) {
        f(&mut lock(&self.shared.state).cfg);
    }

    /// 這段時間連不上，也不回 SSDP；音樂照播
    pub fn refuse(&self, how_long: Duration) {
        self.shared.shut.store(false, Ordering::SeqCst);
        lock(&self.shared.state).down = Some(Instant::now() + how_long);
        self.shared.wake.notify_one();
        // 等到真的關上
        while !self.shared.shut.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// 整台重開：清單、編號、播到哪裡都沒了，音量留著。`moved` 是開回來換一個埠
    pub fn reboot(&self, how_long: Duration, moved: bool) {
        {
            let mut s = lock(&self.shared.state);
            s.deck.reset();
            s.standby = false;
        }
        if moved {
            *lock(&self.shared.port) = 0;
        }
        self.refuse(how_long);
    }

    /// 裡面的程式自己重開又接著播，連線沒有斷：整份清單從 1 重新編號（upmpdcli 後面的 mpd 重開就是這樣）
    pub fn renumber(&self) {
        let d = &mut lock(&self.shared.state).deck;
        d.last_id = 0;
        d.renumber();
    }

    // ---------- 別的 App 插手（不記進 calls） ----------

    pub fn others(&self, what: Other) {
        let mut s = lock(&self.shared.state);
        let d = &mut s.deck;
        match what {
            Other::Clear => d.clear(),
            Other::Add { uri, didl } => {
                let last = d.items.last().map_or(0, |i| i.id);
                d.insert(last, &uri, &didl);
            }
            Other::Delete(id) => {
                d.delete(id);
            }
            Other::Play(id) => d.start(id),
            Other::Resume => d.play(),
            Other::Pause => d.pause(),
            Other::Stop => d.stop(),
            Other::Seek(t) => {
                d.seek(t);
            }
            Other::Volume(v) => s.volume = v,
            Other::Source(i) => s.pick(i),
            Other::Standby(on) => s.sleep(on),
        }
    }

    // ---------- 看它 ----------

    /// 收到的每一個動作，照順序
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.shared.state).calls.clone()
    }

    /// 某個動作收到幾次，例如 `SetVolume`；UDP 的是 `Wake` 這種
    pub fn count(&self, action: &str) -> usize {
        lock(&self.shared.state).calls.iter().filter(|c| c.action == action).count()
    }

    /// 送到了幾次，還沒回的也算（`slow` 的時候 `count` 要等它做完才加）
    pub fn came(&self, action: &str) -> usize {
        lock(&self.shared.state).came.iter().filter(|a| *a == action).count()
    }

    /// 清掉收到的紀錄，後面的斷言只看新的
    pub fn forget(&self) {
        let mut s = lock(&self.shared.state);
        s.calls.clear();
        s.came.clear();
    }

    pub fn now(&self) -> Now {
        let s = lock(&self.shared.state);
        let d = &s.deck;
        let it = d.current.and_then(|c| d.at(c)).map(|i| &d.items[i]);
        Now {
            transport: d.transport,
            id: d.current,
            uri: it.map(|i| i.uri.clone()).unwrap_or_default(),
            title: it.map(|i| i.track.title.clone()).unwrap_or_default(),
            seconds: d.pos,
            ids: d.items.iter().map(|i| i.id).collect(),
            volume: s.volume,
            mute: s.mute,
            standby: s.standby,
            source: s.source,
            repeat: d.repeat,
            shuffle: d.shuffle,
        }
    }

    /// 清單裡每一首的網址
    pub fn uris(&self) -> Vec<String> {
        lock(&self.shared.state).deck.items.iter().map(|i| i.uri.clone()).collect()
    }

    /// 播過、離開了的每一首
    pub fn played(&self) -> Vec<Played> {
        lock(&self.shared.state).deck.played.clone()
    }

    /// 每一次拿檔，連正在拿的
    pub fn fetches(&self) -> Vec<Fetch> {
        lock(&self.shared.state).deck.fetches()
    }

    /// 這個網址完整拿到的內容；沒有一次從頭拿到尾就是 `None`
    pub fn body(&self, uri: &str) -> Option<Vec<u8>> {
        self.fetches().into_iter().find(|f| f.uri == uri && f.from == 0 && f.done).map(|f| f.body)
    }

    /// 等到 `f` 成立，回傳有沒有等到
    pub async fn until(&self, how_long: Duration, f: impl Fn(&Now) -> bool) -> bool {
        let end = Instant::now() + how_long;
        loop {
            if f(&self.now()) {
                return true;
            }
            if Instant::now() > end {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    }
}

/// 別的 App 做的事
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Other {
    Clear,
    /// 加在最後面
    Add { uri: String, didl: String },
    Delete(u32),
    /// 換到這一首
    Play(u32),
    Resume,
    Pause,
    Stop,
    Seek(u32),
    Volume(u32),
    Source(usize),
    Standby(bool),
}

impl Shared {
    fn url(&self) -> String {
        let ip = lock(&self.state).cfg.ip;
        format!("http://{ip}:{}/{}/description.xml", *lock(&self.port), self.udn.replace(':', "-"))
    }

    /// 正在裝死
    fn down(&self) -> bool {
        lock(&self.state).down.is_some()
    }
}

impl State {
    /// 換來源會停掉清單
    fn pick(&mut self, i: usize) {
        if i == self.source {
            return;
        }
        let mpd = self.cfg.like == Like::Upmpdcli;
        if self.source == 0 {
            self.resume = mpd && matches!(self.deck.transport, Transport::Playing | Transport::Buffering);
            self.deck.stop();
        }
        self.source = i;
        if i == 0 && mpd {
            self.deck.renumber();
            if std::mem::take(&mut self.resume) {
                self.deck.play();
            }
        }
    }

    /// 叫它播：OpenHome 自己的會醒來
    fn wake(&mut self) {
        if self.cfg.like == Like::OpenHome && self.faults.asleep == Asleep::Plays {
            self.standby = false;
        }
    }

    /// 問狀態時要回的
    fn view(&self) -> View {
        self.seen().0
    }

    /// 連音量與靜音
    fn seen(&self) -> (View, u32, bool) {
        let old = self.past.front().filter(|_| !self.cfg.lag.is_zero());
        old.map_or_else(|| (self.deck.view(), self.volume, self.mute), |(_, v)| v.clone())
    }

    /// 每走一步記一次，留下剛好 `lag` 以前的
    fn remember(&mut self, now: Instant) {
        if self.cfg.lag.is_zero() {
            return self.past.clear();
        }
        self.past.push_back((now, (self.deck.view(), self.volume, self.mute)));
        while self.past.len() > 1 && now.duration_since(self.past[1].0) >= self.cfg.lag {
            self.past.pop_front();
        }
    }

    fn sleep(&mut self, on: bool) {
        if on {
            self.deck.stop();
        }
        self.standby = on;
    }

    fn press(&mut self, k: Key) {
        self.calls.push(Call { service: "remote".into(), action: format!("{k:?}"), args: Vec::new() });
        match k {
            Key::Play => self.deck.play(),
            Key::Pause => self.deck.pause(),
            Key::Next | Key::Previous => {
                self.deck.skip(k == Key::Next);
            }
            Key::VolumeUp => self.volume = (self.volume + 1).min(self.cfg.volume_max),
            Key::VolumeDown => self.volume = self.volume.saturating_sub(1),
            Key::Mute | Key::Unmute => self.mute = k == Key::Mute,
            Key::RepeatOn | Key::RepeatOff => self.deck.repeat = k == Key::RepeatOn,
            Key::ShuffleOn | Key::ShuffleOff => self.deck.shuffle = k == Key::ShuffleOn,
            Key::Standby | Key::Wake => self.sleep(k == Key::Standby),
        }
    }
}

/// 時間往前走
async fn clock(shared: &Shared) {
    let mut last = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let now = Instant::now();
        let gone = now.duration_since(last).as_secs_f64();
        last = now;
        let mut s = lock(&shared.state);
        let s = &mut *s;
        s.deck.tick(gone * s.cfg.speed, &s.cfg, &s.faults, s.standby);
        s.remember(now);
    }
}
