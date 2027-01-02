//! 播到網路播放機（LUMIN）。佇列、位置、播放次數還是只有 `Player` 那一份，這裡負責讓播放機照著做。
//!
//! 使用者的操作只改記憶體裡的狀態、留下要做的事（`Far` 的 `act`、`pause`……），馬上就回；只有一個背景工作
//! （`Deck`）和播放機說話，一次一件。所以播放機沒有回應時按什麼都不會卡住，也不會有兩件事搶著做。
//! 問到的狀態先和自己剛下的指令對過（`Guard`）：播放機慢一兩秒才跟上，不能當成別人動過。
//!
//! 播放機的清單只放現在這首和接下來的一段（`Player::plan`），每次只增刪不同的那幾首（`Player::step`）。
//! 重複、單曲循環、隨機、睡眠定時都算在 `plan` 裡，不用播放機自己的。
use super::{round2, After, Player, Result, Sleep, State};
use crate::db::lock;
use lumin::{ssdp, Details, Device, Error, Status, Transport};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, Notify};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

type Said<T> = std::result::Result<T, Error>;
pub type Later<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 裝置名稱的開頭，後面是播放機自己的編號（`udn`），換了位址也不變。
const MARK: &str = "lumin/";
/// 清單最多放幾首。大約十三小時，電腦忙或斷線都不會播完就停
const AHEAD: usize = 200;
/// 單曲循環放幾次、佇列很短又重複全部時至少放幾首
const AGAIN: usize = 20;
/// 斷線這麼久以內不說：音樂照播，多半自己就接回來了
const BLINK: Duration = Duration::from_secs(3);
/// 連續這麼多首播不了就停，和在電腦播一樣
const FAILS: u32 = 5;

pub const FIREWALL: &str = "播放機連不到這台電腦拿檔案，可能被防火牆擋住";
const CANNOT: &str = "播放機播不了這首歌";
const REFUSED: &str = "播放機不收這種格式";
const MANY: &str = "連續好幾首播放機都播不了，先停下來";
const DEAF: &str = "播放機叫不醒";
const NOBODY: &str = "連不到播放機";
/// 選過的播放機不在原本的位址了
pub const MOVED: &str = "這台播放機的位址變了，在電腦的輸出選單選它來確認";
const BARRED: &str = "Mac 不讓 Rondo 連到家裡的網路。請到「系統設定」→「隱私權與安全性」→「區域網路」打開 Rondo";

/// 是不是網路播放機。
pub fn is(device: &str) -> bool {
    device.len() > MARK.len() && device.starts_with(MARK)
}

// ---------- 外面提供的 ----------

/// 交給播放機的一首歌。
#[derive(Clone, Debug)]
pub struct Song {
    pub track: lumin::Track,
    /// 送的是原檔還是換過的，訊號路徑用
    pub sent: Value,
}

/// 拿不出一首歌的原因。
#[derive(Clone, Debug, PartialEq)]
pub enum Miss {
    /// 這一首的問題：跳過
    Bad(String),
    /// 整個資料夾連不到、硬碟還在醒來：後面的也一樣，要停在原地等，不能一首一首跳過
    Gone(String),
}

/// 給播放機的音檔從哪裡來。真的在 `server.rs`（用 `feed.rs`），測試用自己的。
pub trait Source: Send + Sync + 'static {
    /// 開始給這台播放機拿檔；已經開著就只換它支援的格式
    fn open(&self, to: IpAddr, accept: Vec<String>) -> Later<'_, Result<()>>;
    fn close(&self);
    /// 網址的開頭。電腦換了位址就會不同，清單裡的要全部換掉
    fn base(&self) -> Option<String>;
    fn song(&self, id: i64) -> Later<'_, std::result::Result<Song, Miss>>;
    /// 現在這首與下一首，換歌時叫一次
    fn ahead(&self, _ids: Vec<i64>) {}
    /// 開了之後播放機來拿過幾次
    fn asked(&self) -> Option<u64> {
        None
    }
    /// 這個網址是我們給的哪一首；Rondo 當掉重開後認得自己放的清單
    fn whose(&self, _url: &str) -> Option<i64> {
        None
    }
    /// 又選了一次播放機：以前給過的網址全部作廢
    fn fresh(&self) -> Later<'_, ()> {
        Box::pin(async {})
    }
    /// 播的時候撐著不讓電腦睡；會一直叫
    fn awake(&self, on: bool);
}

/// 各種時間。平常不用改，測試用。
#[derive(Clone, Debug)]
pub struct Pace {
    /// 多久問一次
    pub tick: Duration,
    /// 指令送出後這麼久以內，問到不同的不算數
    pub lag: Duration,
    /// 一直沒有照做，等這麼久才相信它說的
    pub grace: Duration,
    /// 時間走多快，模擬的播放機可以加速
    pub rate: f64,
    /// 一個動作最多等多久
    pub wait: Duration,
    /// 斷線這麼久以內接回來，才自己從停下的地方接著播
    pub late: Duration,
    /// 連不到時按了播放，等這麼久還是不行就算了，不會之後突然出聲
    pub hope: Duration,
    /// 接回的間隔
    pub back: [Duration; 6],
    pub search: ssdp::Search,
    /// LUMIN 的 UDP 指令送到哪個埠
    pub remote: u16,
}

impl Default for Pace {
    fn default() -> Self {
        let s = Duration::from_secs;
        Self {
            tick: s(1),
            lag: s(2),
            grace: s(6),
            rate: 1.0,
            wait: s(4),
            late: s(600),
            hope: s(45),
            back: [Duration::from_millis(300), s(1), s(2), s(4), s(8), s(15)],
            search: ssdp::Search::default(),
            remote: lumin::remote::PORT,
        }
    }
}

/// 體檢紀錄的一筆。沒有歌名、路徑、網址與位址。
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// Unix 時間
    pub at: f64,
    /// `on` 連上、`lost` 斷線、`back` 接回（`n` 是斷了幾秒）、`kick` 播完就停而自己接下一首、`failed` 播不了（`n` 是連續第幾首）、
    /// `reject` 不收（`n` 是錯誤編號）、`file` 自己這邊拿不出檔案、`folder` 整個資料夾連不到，停下來等、`gaveup` 連續播不了而停下、`timeout` 動作逾時、`reboot` 重開過、
    /// `resume` 接回後自己接著播、`taken` 清單被換掉、`source` 換到別的來源、`added`／`removed` 別人加的與刪的（`n` 是幾首）、
    /// `moved` 別人換歌、`paused`／`resumed`／`stopped` 別人按的、`wake`／`rest` 叫醒與待機、`odd` 回答看不懂或不肯做、`base` 電腦換了位址
    pub kind: &'static str,
    /// 佇列第幾首，從 0 開始
    pub nth: i64,
    /// 播到幾秒
    pub pos: f64,
    pub n: f64,
}

impl Event {
    pub fn json(&self) -> Value {
        json!({"at": self.at, "kind": self.kind, "nth": self.nth, "pos": self.pos, "n": self.n})
    }
}

const LOG: usize = 3000;

/// 認得的與這次找到的播放機，最多留幾台
const KNOWN: usize = 40;

/// 找到過的播放機。編號誰都能照抄，所以選過的連位址一起記：別的位址報同一個編號時不會自己換過去。
#[derive(Clone, Default, PartialEq)]
struct Seen {
    id: String,
    name: String,
    /// 主機一律寫成 IP
    url: Option<String>,
    on: bool,
    /// 在電腦上選過，或用 IP 加過的。只有這些會存起來，手機也只能選這些
    kept: bool,
    /// 另一個位址也說自己是這一台
    other: Option<String>,
}

/// 描述檔的網址，主機寫成 IP。
fn place(d: &Device) -> String {
    lumin::http::Url { host: d.ip.to_string(), ..d.location.clone() }.to_string()
}

fn ip(url: &Option<String>) -> Option<Ipv4Addr> {
    lumin::http::Url::parse(url.as_deref()?)?.ip()
}

/// 選一台播放機的結果。
enum Pick {
    Found(Box<Device>),
    /// 原本的位址沒有回答，別的位址說自己是它：要使用者確認
    Moved,
    Lost,
}

/// 不管選了哪一台都在的：找播放機、設定、體檢紀錄。
pub struct Desk {
    pace: Mutex<Pace>,
    log: Mutex<VecDeque<Event>>,
    seen: Mutex<Vec<Seen>>,
    /// 上次開始找的時間
    looked: Mutex<Option<Instant>>,
    looking: AtomicBool,
    /// 系統不讓我們連到家裡的網路
    barred: AtomicBool,
    /// 睡眠定時到了叫播放機待機
    rest: AtomicBool,
    /// 選輸出裝置的次數；找播放機要幾秒，這中間又選了別的就以後來的為準
    picks: AtomicU64,
    /// 離開的那幾台還在確認有沒有停下來
    bye: Mutex<Vec<Bye>>,
}

/// 離開的一台：怎麼找它、我們放過哪些歌。
struct Bye {
    id: String,
    p: lumin::Player,
    ids: HashSet<u32>,
    job: JoinHandle<()>,
}

impl Default for Desk {
    fn default() -> Self {
        Self {
            pace: Mutex::default(),
            log: Mutex::default(),
            seen: Mutex::default(),
            looked: Mutex::default(),
            looking: AtomicBool::new(false),
            barred: AtomicBool::new(false),
            rest: AtomicBool::new(true),
            picks: AtomicU64::new(0),
            bye: Mutex::default(),
        }
    }
}

impl Desk {
    #[doc(hidden)]
    pub fn pace(&self, f: impl FnOnce(&mut Pace)) {
        f(&mut lock(&self.pace));
    }

    /// 發生過的事，舊的在前。
    pub fn log(&self) -> Vec<Event> {
        lock(&self.log).iter().cloned().collect()
    }

    fn note(&self, e: Event) {
        let mut l = lock(&self.log);
        if l.len() == LOG {
            l.pop_front();
        }
        l.push_back(e);
    }

    pub fn rest(&self) -> bool {
        self.rest.load(SeqCst)
    }

    pub fn set_rest(&self, on: bool) {
        self.rest.store(on, SeqCst);
    }

    /// 找到一台。選過的位址不同時只記下來，不換過去。
    fn found(&self, d: &Device) {
        let (id, url) = (format!("{MARK}{}", d.udn), Some(place(d)));
        let mut l = lock(&self.seen);
        if let Some(s) = l.iter_mut().find(|s| s.id == id) {
            if s.url.is_none() || ip(&s.url) == ip(&url) || !s.kept && !s.on {
                (s.name, s.url, s.on) = (d.name.clone(), url, true);
            } else {
                s.other = url;
            }
        } else {
            // 滿了就不收新的；沒選過的下次沒有回答就會讓出來
            if l.len() < KNOWN {
                l.push(Seen { id, name: d.name.clone(), url, on: true, ..Seen::default() });
            }
        }
        l.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    }

    /// 找完一輪：`all` 是這次有回答的編號與位址。
    fn tidy(&self, all: &HashSet<(String, Option<Ipv4Addr>)>) {
        lock(&self.seen).retain_mut(|s| {
            let there = |u: &Option<String>| u.is_some() && all.contains(&(s.id.clone(), ip(u)));
            let (here, other) = (there(&s.url), there(&s.other));
            if !other {
                s.other = None;
            } else if !here && !s.kept {
                s.url = s.other.take();
            }
            s.on = here || other && !s.kept;
            s.on || s.kept
        });
    }

    /// 使用者要用的就是這一台、這個位址。
    fn keep(&self, id: &str, name: &str, url: Option<String>) {
        let mut l = lock(&self.seen);
        l.retain(|s| s.id != id);
        if l.len() >= KNOWN {
            // 讓位給使用者自己選的
            if let Some(i) = l.iter().position(|s| !s.kept) {
                l.remove(i);
            }
        }
        l.push(Seen { id: id.into(), name: name.into(), url, on: true, kept: true, other: None });
        l.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    }

    /// 在電腦上選過或加過的。
    pub fn kept(&self, id: &str) -> bool {
        lock(&self.seen).iter().any(|s| s.id == id && s.kept)
    }

    /// 選過的這一台現在只有別的位址在回答：原本的位址、新的位址。
    pub fn moved(&self, id: &str) -> Option<(Ipv4Addr, Ipv4Addr)> {
        lock(&self.seen).iter().find(|s| s.id == id && s.kept && !s.on).and_then(|s| ip(&s.url).zip(ip(&s.other)))
    }

    /// 使用者要的這一台在哪個位址：他確認的 `at`，不然是記著的（用 IP 重新加過會換掉）。
    fn at(&self, id: &str, at: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
        at.or_else(|| lock(&self.seen).iter().find(|s| s.id == id).and_then(|s| ip(&s.url)))
    }

    /// 上次關掉前認得的，還不知道在不在。
    pub fn load(&self, v: &Value) {
        self.set_rest(v["rest"] != false);
        *lock(&self.seen) = v["known"].as_array().into_iter().flatten().filter_map(|x| {
            let id = x["id"].as_str().filter(|d| is(d) && d.len() < 300)?;
            Some(Seen { id: id.into(), name: lumin::device::tidy(x["name"].as_str()?), url: x["url"].as_str().filter(|u| u.len() < 1000).map(str::to_string), kept: x["kept"] == true, ..Seen::default() })
        }).take(KNOWN).collect();
    }

    /// 要存起來的：只有選過、加過的。
    pub fn save(&self) -> Value {
        json!({"rest": self.rest(), "known": lock(&self.seen).iter().filter(|s| s.kept).map(|s| json!({"id": s.id, "name": s.name, "url": s.url, "kept": true})).collect::<Vec<_>>()})
    }

    /// 馬上可以再找一次（測試用）。
    #[doc(hidden)]
    pub fn look_again(&self) {
        *lock(&self.looked) = None;
    }

    /// 在背景找一次；正在找、剛找過就不再找。找到的有變時叫 `tell`。
    pub fn look(self_: &Arc<Player>, tell: impl Fn() + Send + Sync + 'static) {
        let me = &self_.far;
        if lock(&me.looked).is_some_and(|t| t.elapsed() < Duration::from_secs(10)) || me.looking.swap(true, SeqCst) {
            return;
        }
        let (weak, search) = (Arc::downgrade(self_), lock(&me.pace).search.clone());
        *lock(&me.looked) = Some(Instant::now());
        tokio::spawn(async move {
            let list = |p: &Player| lock(&p.far.seen).clone();
            let each = |d: &Device| {
                if let Some(p) = weak.upgrade() {
                    let old = list(&p);
                    p.far.found(d);
                    if old != list(&p) {
                        tell();
                    }
                }
                false
            };
            let all: HashSet<_> = ssdp::find_each(&search, each).await.into_iter().map(|d| (format!("{MARK}{}", d.udn), ip(&Some(place(&d))))).collect();
            let Some(p) = weak.upgrade() else { return };
            let (old, no) = (list(&p), p.far.barred());
            p.far.check(all.is_empty()).await;
            p.far.tidy(&all);
            p.far.looking.store(false, SeqCst);
            if old != list(&p) || no != p.far.barred() {
                tell();
            }
        });
    }

    /// 直接用 IP 或描述檔的網址加一台；回傳它的裝置名稱。
    pub async fn add(&self, place: &str) -> Result<String> {
        let search = lock(&self.pace).search.clone();
        let d = ssdp::at(place, &search).await;
        self.check(d.is_err()).await;
        let d = d.map_err(|_| self.barred().unwrap_or("這個位址沒有找到播放機"))?;
        let id = format!("{MARK}{}", d.udn);
        self.keep(&id, &d.name, Some(self::place(&d)));
        Ok(id)
    }

    /// 不再列出這一台。
    pub fn forget(&self, id: &str) {
        lock(&self.seen).retain(|s| s.id != id);
    }

    /// 找使用者選的那一台。只找清單上的、記著的位址；別的位址說自己是它的不用，除非使用者確認了就是 `at`。
    async fn open(&self, id: &str, at: Option<Ipv4Addr>) -> Pick {
        let Some(s) = lock(&self.seen).iter().find(|s| s.id == id).cloned() else { return Pick::Lost };
        let search = lock(&self.pace).search.clone();
        let parse = |u: &Option<String>| lumin::http::Url::parse(u.as_deref()?);
        let d = match (at, parse(&s.url), parse(&s.other)) {
            (Some(at), _, Some(url)) if url.ip() == Some(at) => ssdp::back(&id[MARK.len()..], &url, &search, |_| {}).await,
            (at, Some(url), _) if at.is_none() || url.ip() == at => self.back(id, &url, &search).await,
            _ => None,
        };
        self.check(d.is_none()).await;
        match d {
            Some(d) => Pick::Found(Box::new(d)),
            None if self.moved(id).is_some() => Pick::Moved,
            None => Pick::Lost,
        }
    }

    /// 在記著的位址找這一台；順便記下現在在不在、有沒有別的位址說自己是它。
    async fn back(&self, id: &str, url: &lumin::http::Url, search: &ssdp::Search) -> Option<Device> {
        let mut other = None;
        // 用名稱加的：先問出位址
        let ip = match url.ip() {
            Some(ip) => ip,
            None => timeout(search.read, lumin::http::lookup(&url.host)).await.ok()?.ok()?,
        };
        let url = &lumin::http::Url { host: ip.to_string(), ..url.clone() };
        let d = ssdp::back(&id[MARK.len()..], url, search, |d| other = Some(place(d))).await;
        if let Some(s) = lock(&self.seen).iter_mut().find(|s| s.id == id) {
            s.on = d.is_some();
            if other.is_some() || d.is_none() {
                s.other = other;
            }
        }
        if let Some(d) = &d {
            self.found(d);
        }
        d
    }

    /// 一台都沒找到時，看是不是 Mac 沒有給「區域網路」的權限。
    async fn check(&self, none: bool) {
        self.barred.store(cfg!(target_os = "macos") && none && ssdp::barred().await, SeqCst);
    }

    /// 系統不讓我們找播放機時，要跟使用者說的話。
    pub fn barred(&self) -> Option<&'static str> {
        self.barred.load(SeqCst).then_some(BARRED)
    }
}

// ---------- 狀態 ----------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Link {
    /// 還沒連上過
    Looking,
    On,
    Lost,
}

/// 使用者要它做的事，後來的蓋掉前面的。
#[derive(Clone, Copy, Debug)]
enum Act {
    /// 從 `pos` 秒播佇列現在這首。`auto` 是自己接著播，不叫醒、不切來源
    Start { pos: f64, at: Instant, auto: bool },
    /// 停下來，位置記在 `State::resume`
    Park,
    /// 佇列清空了
    Clear,
    /// 停下來並待機
    Rest,
}

/// 播放機清單裡的一首。
#[derive(Clone, Debug)]
struct Item {
    eid: u32,
    /// 歌曲編號；別人加的是 0
    id: i64,
    url: String,
    dur: f64,
    sent: Value,
    /// 別人加的，顯示用
    guest: Option<(String, String)>,
    /// 正要刪掉
    doomed: bool,
}

pub(super) struct Far {
    pub(super) id: String,
    name: String,
    url: Option<String>,
    link: Link,
    /// 最後一次問到、或開始找的時間
    since: Instant,
    p: Option<lumin::Player>,
    /// 清單是我們放的，而且沒有被換掉
    mine: bool,
    /// 為什麼沒有在播：見 `state`
    why: Option<&'static str>,
    list: Vec<Item>,
    /// 我們刪掉的編號；狀態慢的播放機一時還會說在播它
    past: VecDeque<u32>,
    /// 播放機最後在播的那一項
    at: Option<u32>,
    act: Option<Act>,
    pause: Option<bool>,
    /// 暫停時拉的進度，等繼續播才送
    seek: Option<f64>,
    turn: Option<u32>,
    /// 音量要加減多少（百分比）：送的時候才問它現在多大，別人剛調過也從那裡算起
    nudge: Option<f64>,
    /// 它可能正在播我們的歌；叫它停的還沒送到之前都是
    loud: bool,
    /// 清單和佇列可能不同了
    dirty: bool,
    wake: Arc<Notify>,
    /// 音量與上限；沒有這個服務、還沒問到就沒有
    vol: Option<(u32, u32)>,
    mute: bool,
    details: Option<Details>,
    /// 拉進度之前的 `seen`；沒有送到就用回它
    before: Option<(Instant, f64, bool)>,
    /// 最後一次真的問到：什麼時候、幾秒、有沒有在走
    seen: Option<(Instant, f64, bool)>,
    task: Option<JoinHandle<()>>,
    /// 這首從什麼時候、第幾秒開始聽的。播放機說播完了，也要真的過了那麼久才算播放次數
    heard: (Instant, f64),
    /// 時間走多快、差多少以內不計較
    clock: (f64, f64),
    /// 上一首算了次數，但時間沒有過那麼久
    leapt: bool,
}

impl Far {
    fn new(id: &str, name: &str, url: Option<String>) -> Self {
        Self {
            id: id.into(), name: name.into(), url, link: Link::Looking, since: Instant::now(), p: None, mine: false, why: None, list: Vec::new(), past: VecDeque::new(), at: None, act: None, pause: None,
            seek: None, turn: None, nudge: None, loud: false, dirty: false, wake: Arc::default(), vol: None, mute: false, details: None, before: None, seen: None, task: None,
            heard: (Instant::now(), 0.0), clock: (1.0, 3.0), leapt: false,
        }
    }

    /// 上次關掉時選的播放機。
    pub(super) fn saved(s: &Value) -> Option<Box<Self>> {
        let id = s["far"]["id"].as_str().filter(|d| is(d))?;
        Some(Box::new(Self::new(id, s["far"]["name"].as_str().unwrap_or_default(), s["far"]["url"].as_str().map(str::to_string))))
    }

    pub(super) fn settings(&self, v: &mut Value) {
        // `device` 還是電腦上的：退回舊版時從原本的裝置出聲，音量也是它的，不會換到別的喇叭突然很大聲
        v["far"] = json!({"id": self.id, "name": self.name, "url": self.url});
    }

    pub(super) fn volume(&self) -> f64 {
        self.vol.map_or(100.0, |(v, max)| (f64::from(v) * 1000.0 / f64::from(max.max(1))).round() / 10.0)
    }

    fn shown(&self) -> &'static str {
        match self.link {
            Link::Looking => "looking",
            Link::Lost if self.since.elapsed() >= BLINK => "lost",
            _ => "on",
        }
    }

    pub(super) fn state(&self, v: &mut Value) {
        let on = self.shown();
        // mpv 說的輸出、濾鏡都和播放機無關，留著會讓訊號路徑說錯
        (v["out"], v["level"], v["broken"]) = (json!({}), Value::Null, json!(false));
        (v["device"], v["device_name"], v["volume"]) = (json!(self.id), json!(self.name), json!(self.volume()));
        let now = self.at.and_then(|e| self.list.iter().find(|x| x.eid == e));
        let details = self.details.as_ref().map(|d| json!({"codec": d.codec, "rate": d.rate, "bits": d.bits, "bitrate": d.bitrate, "lossless": if d.codec.is_empty() { None } else { Some(d.lossless) }}));
        v["far"] = json!({
            "id": self.id, "name": self.name, "link": on, "lost": if on == "on" { 0 } else { self.since.elapsed().as_secs() }, "mine": self.mine, "why": self.why,
            "guest": now.and_then(|x| x.guest.as_ref()).map(|g| json!({"title": g.0, "artist": g.1})),
            "adjustable": self.vol.is_some(), "mute": self.mute, "details": details.filter(|_| v["idle"] == false), "sent": now.map(|x| x.sent.clone()),
        });
    }

    /// 照真的過了多久算，這首最多聽到幾秒。
    fn most(&self) -> f64 {
        self.heard.1 + self.heard.0.elapsed().as_secs_f64() * self.clock.0 + self.clock.1
    }

    /// 有事要馬上做
    fn urgent(&self, paused: bool) -> bool {
        self.act.is_some() || self.pause.is_some() || self.turn.is_some() || self.nudge.is_some() || self.seek.is_some() && !paused
    }

    fn forget(&mut self, eid: u32) {
        self.list.retain(|x| x.eid != eid);
        if self.past.len() == 500 {
            self.past.pop_front();
        }
        self.past.push_back(eid);
    }

    /// 這一項是我們放的
    fn ours(&self, eid: u32) -> bool {
        self.list.iter().any(|x| x.eid == eid && x.guest.is_none()) || self.past.contains(&eid)
    }

    /// 清單整個清掉了
    fn wipe(&mut self) {
        while let Some(x) = self.list.first() {
            self.forget(x.eid);
        }
        self.at = None;
    }

    fn hush(&mut self) {
        (self.act, self.pause, self.seek) = (None, None, None);
    }

    fn place(&self, eid: Option<i64>) -> Option<usize> {
        self.list.iter().position(|x| Some(i64::from(x.eid)) == eid)
    }
}

/// 換輸出之前在做什麼，換過去之後照做。
struct Was {
    playing: bool,
    pos: f64,
    counted: bool,
    /// 停在中間
    loaded: bool,
}

impl State {
    /// 聲音不從 mpv 出來時它說的話：只記裝置清單與輸出，切回來才不會是舊的。
    pub(super) fn aside(&mut self, m: &Value) {
        let name = m["name"].as_str().unwrap_or_default();
        if m["event"] == "property-change" && !matches!(name, "time-pos" | "duration" | "pause") {
            let idle = self.idle;
            self.prop(name, &m["data"], &mut After::default());
            self.idle = idle;
        }
    }

    /// 停下來，記住位置；按播放再從這裡開始。
    fn park(&mut self) {
        if let Some(id) = self.current().filter(|_| self.live || self.resume.is_some()) {
            self.resume = Some((id, self.pos, self.done()));
        }
        (self.live, self.idle, self.on, self.hold, self.slow) = (false, true, None, None, false);
    }

    /// 和 `count` 一樣，但播放機說播到了，還要真的過了那麼久。
    /// 有人在它自己的 App 拉到後面也會這樣，所以放過一次；接下來要有一首真的聽夠了才再放過，說謊的一直換歌也只多得到一次。
    fn count_far(&mut self, ended: bool, after: &mut After) {
        let honest = self.far.as_ref().is_none_or(|f| f.most() >= (self.dur / 2.0).min(240.0));
        if !honest && self.far.as_ref().is_some_and(|f| f.leapt) {
            return;
        }
        let mut a = After::default();
        self.count(ended, &mut a);
        if let (Some(id), Some(f)) = (a.played, &mut self.far) {
            (after.played, f.leapt) = (Some(id), !honest);
        }
    }

    /// 播放機應該播到幾秒了。
    fn guess(&self, rate: f64) -> f64 {
        let Some((at, pos, on)) = self.far.as_ref().and_then(|f| f.seen) else { return self.pos };
        pos + if on { at.elapsed().as_secs_f64() * rate } else { 0.0 }
    }

    /// 把第 `i` 首搬到前面的第 `to` 首。
    fn bring(&mut self, i: i64, to: i64) {
        let id = self.queue.remove(i as usize);
        self.queue.insert(to as usize, id);
        self.entry.values_mut().for_each(|x| *x = if *x == i { to } else if (to..i).contains(x) { *x + 1 } else { *x });
    }

    /// 播放機那邊有人拿掉第 `i` 首：佇列跟著拿掉。
    fn cut_out(&mut self, i: i64) {
        self.queue.remove(i as usize);
        self.relocate(|x| (x != i).then_some(if x > i { x - 1 } else { x }));
        if i < self.index {
            self.index -= 1;
        }
    }
}

// ---------- 使用者的操作 ----------

impl Player {
    pub(super) fn is_far(&self) -> bool {
        self.st().far.is_some()
    }

    fn poke_far(&self) {
        if let Some(f) = &self.st().far {
            f.wake.notify_one();
        }
    }

    /// 佇列變了：背景的工作會讓播放機的清單跟上。不是播放機時回傳假。
    pub(super) fn far_dirty(&self) -> bool {
        let mut s = self.st();
        let Some(f) = &mut s.far else { return false };
        f.dirty = true;
        f.wake.notify_one();
        true
    }

    pub(super) fn far_jump(&self, i: i64, paused: bool, from: (f64, bool)) -> bool {
        {
            let mut s = self.st();
            let s = &mut *s;
            let Some(f) = &mut s.far else { return false };
            f.hush();
            (f.why, f.seen, f.details) = (None, None, None);
            (s.next, s.index, s.pos, s.fails, s.skipped, s.finished, s.counted) = (None, i, from.0, 0, 0, false, true);
            (s.hold, s.tries, s.base, s.resume, s.on, s.error, s.paused, s.slow) = (None, 0, from, None, None, None, paused, false);
            (s.live, s.idle) = (true, false);
            if from.0 <= 0.0 {
                s.dur = 0.0; // 前一首的長度，新的開始播才知道
            }
            f.act = Some(if paused { Act::Park } else { Act::Start { pos: from.0, at: Instant::now(), auto: false } });
            if paused {
                s.park();
            }
        }
        self.poke_far();
        self.host.changed(true);
        true
    }

    /// 佇列清空了。
    pub(super) fn far_clear(&self) -> bool {
        let mut s = self.st();
        let s = &mut *s;
        let Some(f) = &mut s.far else { return false };
        f.hush();
        (f.act, f.why, f.seen) = (Some(Act::Clear), None, None);
        (s.idle, s.on, s.resume, s.slow, s.error) = (true, None, None, false, None);
        f.wake.notify_one();
        true
    }

    pub(super) fn far_pause(&self, on: bool) -> bool {
        {
            let mut s = self.st();
            let s = &mut *s;
            let Some(f) = &mut s.far else { return false };
            s.paused = on;
            if !on {
                f.pause = Some(false);
            } else if matches!(f.act, Some(Act::Start { .. })) {
                // 還沒開始播
                f.hush();
                f.act = Some(Act::Park);
                s.park();
            } else if s.live {
                f.pause = Some(true);
            }
        }
        self.poke_far();
        self.host.changed(false);
        true
    }

    pub(super) fn far_seek(&self, t: f64) -> bool {
        {
            let mut s = self.st();
            let s = &mut *s;
            let Some(f) = &mut s.far else { return false };
            // 正在播別人插進來的，不是我們的歌
            if !s.live || f.at.is_some_and(|e| f.list.iter().any(|x| x.eid == e && x.guest.is_some())) {
                return true;
            }
            let t = if s.dur > 1.0 { t.min(s.dur - 1.0) } else { t };
            if let Some(Act::Start { pos, .. }) = &mut f.act {
                *pos = t;
            } else if f.link == Link::On || s.paused {
                f.seek = Some(t);
            } else {
                // 連不到：接回來時早就過去了
                return true;
            }
            (s.pos, s.base.0) = (t, s.base.0.min(t));
            f.heard = (Instant::now(), t);
            f.before = f.seen.take().or(f.before);
        }
        self.poke_far();
        self.host.changed(false);
        true
    }

    /// 只有使用者動了才會送。還不知道現在多大、連不到、不能調的都不動。
    pub(super) fn far_volume(&self, v: f64) -> bool {
        {
            let mut s = self.st();
            let Some(f) = &mut s.far else { return false };
            if let (Some((now, max)), Link::On) = (&mut f.vol, f.link) {
                *now = (v / 100.0 * f64::from(*max)).round() as u32;
                (f.turn, f.nudge) = (Some(*now), None);
            }
        }
        self.poke_far();
        self.host.changed(false);
        true
    }

    /// 快速鍵：大聲或小聲一點。記得的音量可能是舊的（別人剛在播放機那邊調小），從那裡加會突然很大聲。
    pub(super) fn far_nudge(&self, by: f64) -> bool {
        {
            let mut s = self.st();
            let Some(f) = &mut s.far else { return false };
            if f.vol.is_some() && f.link == Link::On {
                f.nudge = Some(f.nudge.unwrap_or(0.0) + by);
            }
        }
        self.poke_far();
        true
    }

    /// 睡眠定時到了。
    pub(super) fn far_doze(&self) -> bool {
        {
            let mut guard = self.st();
            let s = &mut *guard;
            let Some(f) = &mut s.far else { return false };
            if !self.far.rest() {
                drop(guard);
                return self.far_pause(true);
            }
            f.hush();
            f.act = Some(Act::Rest);
            s.paused = true;
            if s.live {
                s.park();
            }
        }
        self.poke_far();
        true
    }

    fn was(&self) -> Was {
        let s = self.st();
        let hold = s.held();
        let loaded = s.current().is_some() && (s.live || hold.is_some() || s.resume.is_some());
        Was { playing: loaded && !s.paused && (s.live && s.hold.is_none() || hold.is_some_and(|h| h.auto)), pos: s.pos, counted: s.done(), loaded }
    }

    /// 換好輸出了：照原本的樣子接下去。
    async fn arrive(&self, w: Was) -> Result<()> {
        let i = {
            let mut s = self.st();
            s.live = w.loaded;
            s.resume = None;
            if !w.playing {
                (s.on, s.base) = (None, (w.pos, w.counted));
                s.park();
            }
            s.index
        };
        if w.playing { self.jump_from(i, false, (w.pos, w.counted), 0).await } else { self.host.changed(true); Ok(()) }
    }

    /// 改用這台播放機。找到了才換；找的時候原本的照播。`at` 是使用者確認過的新位址。
    pub async fn far_choose(&self, d: &str, at: Option<Ipv4Addr>) -> Result<()> {
        let src = self.host.source().ok_or("沒有這個輸出裝置")?;
        let turn = self.far.picks.fetch_add(1, SeqCst) + 1;
        let now = self.st().far.as_ref().and_then(|f| ip(&f.url));
        if self.device() == d && self.far.at(d, at).is_none_or(|a| Some(a) == now) {
            return Ok(());
        }
        let dev = match self.far.open(d, at).await {
            Pick::Found(dev) => dev,
            Pick::Moved => return Err(MOVED.into()),
            Pick::Lost => return Err("找不到這台播放機".into()),
        };
        let _op = self.op().await;
        if self.far.picks.load(SeqCst) != turn || self.st().closing {
            return Ok(());
        }
        let was = self.was();
        if self.is_far() {
            self.far_stop(Duration::from_millis(1500), false).await;
        }
        src.fresh().await;
        self.far.keep(d, &dev.name, Some(place(&dev)));
        {
            let _one = self.load.lock().await;
            let linked = {
                let mut s = self.st();
                s.far = Some(Box::new(Far::new(d, &dev.name, Some(place(&dev)))));
                // mpv 載入過的都不算了
                s.entry.clear();
                s.outdated.clear();
                s.made.clear();
                s.cuts.clear();
                (s.next, s.early, s.ended_early, s.flow, s.run, s.drain, s.on, s.still) = (None, None, None, None, false, false, None, None);
                (s.filter, s.level, s.broken, s.error, s.slow, s.hold) = (String::new(), None, false, None, false, None);
                (s.live, s.idle) = (false, true);
                s.link.is_some()
            };
            if linked {
                let _ = timeout(Duration::from_secs(2), self.cmd(json!(["stop"]))).await;
            }
        }
        self.far_run(src);
        self.arrive(was).await
    }

    /// 從播放機換回電腦：它停了才出聲。
    pub(super) async fn far_home(&self, device: Option<String>, exclusive: Option<bool>, again: bool) -> Result<()> {
        let Some(d) = device else {
            // 只改電腦的獨占模式，下次切回來用
            if let Some(on) = exclusive {
                (self.st().exclusive, self.st().freed) = (on, false);
                if self.up().await {
                    self.set_exclusive(on).await?;
                    self.tell_volume().await?;
                }
            }
            self.host.changed(false);
            return Ok(());
        };
        self.far.picks.fetch_add(1, SeqCst);
        self.alive().await?;
        let all = self.cmd(json!(["get_property", "audio-device-list"])).await?;
        if !(self.null_audio && d == "null" || super::speaker(&d) && all.as_array().is_some_and(|a| a.iter().any(|x| x["name"] == json!(d)))) {
            return Err("沒有這個輸出裝置".into());
        }
        let was = self.was();
        self.far_stop(Duration::from_millis(1500), false).await;
        {
            let mut s = self.st();
            s.far = None;
            s.entry.clear();
            s.outdated.clear();
            (s.live, s.idle, s.on, s.slow, s.error) = (false, true, None, false, None);
        }
        let r = self.output_now(Some(d), exclusive, again).await;
        self.arrive(was).await.and(r)
    }

    /// 電腦這邊的音量，播到播放機時也改得到；不出聲的時候才叫。
    pub(crate) async fn home_volume(&self, v: Option<f64>) -> Result<f64> {
        if let Some(v) = v {
            self.st().volume = v;
            if self.connected() {
                self.tell_volume().await?;
            }
        }
        Ok(self.st().volume)
    }

    /// 不再管這台播放機；我們的歌還在播就停下來。最多等 `most`，連不到的在背景再試一陣子。
    /// `quit`：關程式時別人插進來的那首讓它播完；換輸出時照樣要停，不然會兩邊一起響。
    async fn far_stop(&self, most: Duration, quit: bool) {
        let (task, id, p, ids, urls, sure) = {
            let mut s = self.st();
            let live = s.live;
            let Some(f) = &mut s.far else { return };
            let ids: HashSet<u32> = f.list.iter().filter(|x| x.guest.is_none()).map(|x| x.eid).chain(f.past.iter().copied()).collect();
            let urls: HashSet<String> = f.list.iter().filter(|x| x.guest.is_none()).map(|x| x.url.clone()).collect();
            // 連不到的時候離開，不知道回來時是不是還在播我們的
            let guest = f.list.iter().any(|x| Some(x.eid) == f.at && x.guest.is_some());
            let sure = f.link != Link::Lost && !(quit && guest);
            f.hush();
            // 畫面已經說停了，叫它停的可能還沒送到
            let on = std::mem::take(&mut f.mine) && (live || std::mem::take(&mut f.loud));
            (f.task.take(), f.id.clone(), f.p.clone().filter(|_| on), ids, urls, sure)
        };
        // 說到一半的不要了：之後才不會又叫它播
        if let Some(t) = task {
            t.abort();
            let _ = t.await;
        }
        if let Some(p) = p {
            let (tell, told) = oneshot::channel();
            let lag = lock(&self.far.pace).lag;
            let job = tokio::spawn(bye(p.clone(), ids.clone(), urls, sure, lag, tell));
            {
                let mut all = lock(&self.far.bye);
                all.retain(|b| !b.job.is_finished());
                all.push(Bye { id, p, ids, job });
            }
            let _ = timeout(most, told).await;
        }
        if let Some(src) = self.host.source() {
            src.awake(false);
            src.close();
        }
    }

    /// 要結束程式了：和在電腦播一樣，關掉就沒有聲音。位置留著，下次停在那裡。
    pub async fn far_quit(&self) {
        if !self.is_far() {
            return;
        }
        self.far_stop(Duration::from_secs(2), true).await;
        self.st().park();
    }

    /// 開程式時：上次選的是播放機，在背景找它。
    pub(super) fn far_begin(&self) {
        if !self.is_far() {
            return;
        }
        let now = self.st().far.as_ref().map(|f| (f.id.clone(), f.name.clone(), f.url.clone()));
        if let Some((id, name, url)) = now.filter(|f| !self.far.kept(&f.0)) {
            // 舊版存的沒有記哪幾台選過；現在用的一定是
            self.far.keep(&id, &name, url);
        }
        match self.host.source() {
            Some(src) => self.far_run(src),
            None => self.st().far = None,
        }
    }

    fn far_run(&self, src: Arc<dyn Source>) {
        // 換回同一台：還沒停下來的改由新的接手。別台的繼續叫它停
        let id = self.device();
        let old = {
            let mut all = lock(&self.far.bye);
            all.iter().position(|b| b.id == id && !b.job.is_finished()).map(|i| all.swap_remove(i))
        };
        if let Some(b) = old {
            b.job.abort();
            if let Some(f) = &mut self.st().far {
                (f.p, f.mine, f.loud, f.act) = (Some(b.p), true, true, Some(Act::Park));
                f.past.extend(b.ids);
            }
        }
        let deck = Deck {
            me: self.me.clone(), src, pace: lock(&self.far.pace).clone(), p: None, ready: false, max: AHEAD as u32 + 1, tries: 0, told: false, renew: false, gap: false, tracks: 0, reborn: false, ahead: false, doubt: false, back: None, ahead_of: None, holds: 0, own: 0, last: None, beat: 0, edited: None, odd: 0,
            unsure: false, astray: 0, tried: None, guard: None, halted: None, began: false, pressed: None, skips: 0, ago: Duration::ZERO, glance: None, starting: None, edge: None, cut: None, mark: 0, retried: None, since: 0, bad: HashMap::new(), base: None, turned: None, waited: None,
        };
        if let Some(f) = &mut self.st().far {
            f.clock = (deck.pace.rate, deck.slack());
            f.task = Some(tokio::spawn(deck.run()));
        }
    }

    /// 現在這台播放機，問型號與韌體用；還沒連上過是空的。
    pub fn far_device(&self) -> Option<lumin::Player> {
        self.st().far.as_ref()?.p.clone()
    }

    /// 可以選的播放機。
    ///
    /// 兩個位址都有人說自己是同一台時兩台都列，各自寫位址（`at`）；使用者選的、先看到的在前面，另一台帶 `other`。
    pub fn far_list(&self) -> Vec<Value> {
        let (id, link) = { let s = self.st(); s.far.as_ref().map_or((String::new(), ""), |f| (f.id.clone(), f.shown())) };
        lock(&self.far.seen).iter().flat_map(|s| {
            let on = if s.id == id { link == "on" } else { s.on };
            let mut one = json!({"name": s.id, "description": s.name, "far": true, "on": on, "kept": s.kept});
            let two = s.other.as_ref().filter(|_| on).map(|_| {
                one["at"] = json!(ip(&s.url));
                json!({"name": s.id, "description": s.name, "far": true, "on": true, "kept": false, "at": ip(&s.other), "other": true})
            });
            std::iter::once(one).chain(two)
        }).collect()
    }

    /// 給過播放機的網址（`/代號/編號.副檔名`）現在還在不在它的清單裡，以及最後一次問到它的時間。沒選播放機是 None。
    pub fn far_holds(&self, path: &str) -> Option<(bool, Instant)> {
        let s = self.st();
        let f = s.far.as_ref()?;
        Some((f.list.iter().any(|x| x.url.ends_with(path)), f.since))
    }

    // ---- 清單要放什麼 ----

    /// 現在這首之後要放的：佇列位置與歌曲編號。連續 `FAILS` 首放不進去就到此為止。
    fn plan(&self, most: usize, bad: &HashMap<i64, Bad>) -> Vec<(i64, i64)> {
        let (all, album) = {
            let s = self.st();
            let (n, at) = (s.len(), s.index);
            let Some(now) = s.current() else { return Vec::new() };
            let one = s.repeat == "one";
            let most = most + bad.len();
            let take = |r: std::ops::Range<i64>| r.map(|i| (i, s.queue[i as usize]));
            let all: Vec<(i64, i64)> = match s.sleep {
                Some(Sleep::Track) => Vec::new(),
                Some(Sleep::Album) if one => Vec::new(),
                _ if one => vec![(at, now); AGAIN],
                Some(Sleep::Album) => take(at + 1..n).take(most).collect(),
                _ if s.repeat == "all" => (0..).flat_map(|_| take(0..n)).skip(at as usize + 1).take(most.min(AGAIN.max(n as usize))).collect(),
                _ => take(at + 1..n).take(most).collect(),
            };
            (all, (s.sleep == Some(Sleep::Album)).then_some(now))
        };
        let mut all = all;
        if let Some(now) = album {
            // 播完這張就停：只放接著的同一張
            let mut was = self.host.album(now);
            let n = all.iter().take_while(|x| {
                let a = self.host.album(x.1);
                let same = a.is_some() && a == was;
                was = a;
                same
            }).count();
            all.truncate(n);
            self.st().same = all.first().map(|x| (now, x.1));
        }
        let (mut out, mut run) = (Vec::new(), 0);
        for x in all {
            // 下一首就要播的早一點再試，後面的不急
            let wait = Duration::from_secs(if out.is_empty() { 5 } else { 60 });
            let b = bad.get(&x.1);
            // 資料夾連不到：放到這裡為止，不然會跳過它後面的
            if b.is_some_and(|b| b.gone && b.at.elapsed() < Duration::from_secs(15)) {
                break;
            }
            if b.is_some_and(|b| !b.gone && b.at.elapsed() < wait) {
                // 真的解不開的不算：後面的還是要播
                run += u32::from(!b.is_some_and(|b| locked(&b.why)));
                if run >= FAILS {
                    break;
                }
                continue;
            }
            run = 0;
            out.push(x);
            if out.len() == most {
                break;
            }
        }
        out
    }

    /// 播放機清單裡緊接著現在這首的。
    fn next_up(&self) -> Option<u32> {
        let s = self.st();
        let f = s.far.as_ref()?;
        f.list.get(f.place(s.on)? + 1).map(|x| x.eid)
    }

    /// 讓播放機的清單和佇列一樣，下一步要做什麼。留得住的都留著，只動不同的。
    fn step(&self, most: usize, bad: &HashMap<i64, Bad>, base: Option<&str>) -> Step {
        let plan = self.plan(most, bad);
        let mut s = self.st();
        let s = &mut *s;
        let Some(f) = &mut s.far else { return Step::Done };
        let Some(c) = f.place(s.on) else { return Step::Done };
        // 播過的
        if let Some(x) = f.list[..c].iter().find(|x| x.guest.is_none()) {
            return Step::Drop(x.eid);
        }
        let own: Vec<&Item> = f.list[c + 1..].iter().filter(|x| x.guest.is_none()).collect();
        let mut spots: HashMap<i64, VecDeque<usize>> = HashMap::new();
        plan.iter().enumerate().for_each(|(j, x)| spots.entry(x.1).or_default().push_back(j));
        let fits = |x: &Item| !x.doomed && base.is_none_or(|b| x.url.starts_with(b));
        let at: Vec<Option<usize>> = own.iter().map(|x| if fits(x) { spots.get_mut(&x.id)?.pop_front() } else { None }).collect();
        let keep = rising(&at);
        let mut have = vec![None; plan.len()];
        let mut gone = None;
        let next = f.list[c + 1..].first().map(|x| x.eid);
        for ((x, j), keep) in own.iter().zip(&at).zip(keep) {
            match j.filter(|_| keep) {
                Some(j) => {
                    s.entry.insert(x.eid.into(), plan[j].0);
                    have[j] = Some(x.eid);
                }
                None => {
                    // 緊接著的那首可能已經在播了：真的刪掉時才忘掉它是第幾首
                    if next != Some(x.eid) {
                        s.entry.remove(&x.eid.into());
                    }
                    gone = gone.or(Some(x.eid));
                }
            }
        }
        if let Some(eid) = gone {
            return Step::Drop(eid);
        }
        let mut after = f.list[c].eid;
        for (h, (i, id)) in have.iter().zip(&plan) {
            match h {
                Some(eid) => after = *eid,
                None => return Step::Add { after, i: *i, id: *id },
            }
        }
        f.dirty = false;
        s.outdated.clear();
        Step::Done
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Drop(u32),
    /// 放在 `after` 後面，是佇列的第 `i` 首
    Add { after: u32, i: i64, id: i64 },
    Done,
}

/// 別人加的歌怎麼稱呼。每次狀態有變都會送到每個畫面，所以不能太長。
fn guest(t: &lumin::Track) -> (String, String) {
    let short = |s: &str| s.chars().take(300).collect::<String>();
    (short(&t.title), short(&t.artists.join(", ")))
}

/// 哪些留著就能維持順序，而且留得最多（最長遞增子序列）。
fn rising(at: &[Option<usize>]) -> Vec<bool> {
    let mut ends: Vec<usize> = Vec::new(); // 長度 n+1 的結尾在哪一個
    let mut before = vec![None; at.len()];
    for (k, v) in at.iter().enumerate() {
        let Some(v) = v else { continue };
        let n = ends.partition_point(|e| at[*e] < Some(*v));
        before[k] = n.checked_sub(1).map(|n| ends[n]);
        if n == ends.len() { ends.push(k) } else { ends[n] = k }
    }
    let mut keep = vec![false; at.len()];
    let mut k = ends.last().copied();
    while let Some(i) = k {
        keep[i] = true;
        k = before[i];
    }
    keep
}

/// 離開的那一台：停下來，再確認它真的停了。連不到就隔一下再試，十分鐘後算了。
async fn bye(p: lumin::Player, ids: HashSet<u32>, urls: HashSet<String>, sure: bool, lag: Duration, tell: oneshot::Sender<()>) {
    let end = Instant::now() + Duration::from_secs(600);
    let (mut tell, mut quiet) = (Some(tell), 0);
    // 連不到過的，回來時可能重開過，編號會和別人的重複：看它播的網址是我們的才停
    let (mut stop, mut away, mut first) = (sure, !sure, true);
    while Instant::now() < end && quiet < 2 {
        if stop {
            match p.stop().await {
                Ok(()) => drop(tell.take().map(|t| t.send(()))),
                Err(_) => away = true,
            }
        }
        // 還沒叫它停的，第一次馬上看
        if stop || !std::mem::take(&mut first) {
            sleep(lag.min(Duration::from_millis(1200))).await;
        }
        match p.status().await {
            Ok(st) => {
                // 別人拿去播別的就不要管
                stop = st.transport != Transport::Stopped && st.id.is_some_and(|i| ids.contains(&i));
                if let Some(id) = st.id.filter(|_| stop && away) {
                    match p.read(id).await { Ok(e) => stop = urls.contains(&e.uri), Err(_) => { stop = false; continue } }
                }
                quiet = if stop { 0 } else { quiet + 1 };
                if !stop {
                    tell.take().map(|t| t.send(()));
                }
            }
            Err(_) => (stop, away) = (false, true),
        }
    }
}

// ---------- 盯著播放機 ----------

/// 這首自己真的解不開，和播放機、網路都無關。
fn locked(why: &str) -> bool {
    crate::tags::REASONS.contains(&why)
}

/// 放不進播放機的歌。
struct Bad {
    at: Instant,
    why: String,
    /// 不是這首的問題
    gone: bool,
}

/// 剛下的指令。還沒看到它照做以前，問到的可能是之前的。
#[derive(Clone, Copy, Debug)]
struct Guard {
    at: Instant,
    seen: bool,
    want: Want,
}

#[derive(Clone, Copy, Debug)]
enum Want {
    /// 正在播這一項，大約在這一秒
    Play(u32, f64),
    Pause,
    Resume,
    /// 沒有在播
    Quiet,
}

impl Guard {
    fn new(want: Want) -> Option<Self> {
        Some(Self { at: Instant::now(), seen: false, want })
    }

    fn fits(&self, st: &Status, pace: &Pace) -> bool {
        let on = matches!(st.transport, Transport::Playing | Transport::Buffering);
        match self.want {
            Want::Play(eid, pos) => {
                let t = f64::from(st.seconds);
                on && st.id == Some(eid) && t <= pos + self.at.elapsed().as_secs_f64() * pace.rate + 3.0 && t + 3.0 >= pos
            }
            Want::Pause => !on,
            Want::Resume => on,
            // 本來就暫停著的，叫它停之前問到的還是暫停
            Want::Quiet => st.transport == Transport::Stopped,
        }
    }
}

/// 看過狀態之後要做的。
enum Todo {
    Nothing,
    /// 清單好像被動過
    Check,
    /// 停在中間：問它為什麼
    Why,
    /// 連續播不了
    GiveUp,
    /// 佇列第 `i` 首沒有播完就過去了：先看看是不是整個資料夾連不到。不是的話，`missed` 是播不了的那幾首
    /// `leap`：一下子跳過太多首，不會是人按的
    Ask { i: i64, pos: f64, done: bool, missed: Vec<i64>, leap: bool },
}

#[derive(Default)]
struct News {
    played: Vec<i64>,
    changed: Option<bool>,
}

impl News {
    fn tell(&mut self, queue: bool) {
        self.changed = Some(queue || self.changed == Some(true));
    }

    fn count(&mut self, s: &mut State, ended: bool) {
        let mut a = After::default();
        s.count_far(ended, &mut a);
        self.played.extend(a.played);
    }
}

struct Deck {
    me: Weak<Player>,
    src: Arc<dyn Source>,
    pace: Pace,
    p: Option<lumin::Player>,
    /// 連上過
    ready: bool,
    max: u32,
    tries: usize,
    /// 斷線已經說過了
    told: bool,
    /// 斷過線，清單還沒重新認過
    renew: bool,
    /// 斷過線，還沒對過播到哪裡
    gap: bool,
    /// 它說開機後播過幾首；變少就是重開過
    tracks: u32,
    /// 重開過，還沒重新播
    reborn: bool,
    /// 播完就停的時候，它說的是下一首；斷線回來才分得出停在的那首播過沒有
    ahead: bool,
    /// 剛看到不太可能的秒數
    doubt: bool,
    /// 剛接回來的時候
    back: Option<Instant>,
    /// 看過檔案有沒有換過的下一首
    ahead_of: Option<u32>,
    /// 資料夾連不到，試過幾次了
    holds: usize,
    /// 連續幾首是我們自己拿不出來的
    own: u32,
    last: Option<Instant>,
    beat: u64,
    /// 最後一次動它的清單
    edited: Option<Instant>,
    odd: u32,
    /// 有動作逾時，不知道做了沒
    unsure: bool,
    /// 連續幾次因為前面那首不見了而放不進去
    astray: u32,
    /// 逾時的 `Insert`
    tried: Option<Item>,
    guard: Option<Guard>,
    /// 看到它停了：什麼時候、那時應該播到幾秒
    halted: Option<(Instant, f64)>,
    /// 這首真的開始了
    began: bool,
    /// 這首是有人在播放機那邊換到的，什麼時候；還沒開始又被換掉的不是播不了
    pressed: Option<Instant>,
    /// 這樣連續換了幾首都沒有開始
    skips: u32,
    /// 上一次看狀態到這一次隔了多久
    ago: Duration,
    glance: Option<Instant>,
    /// 正要播，中途重新認清單；是不是自己接著播的
    starting: Option<bool>,
    /// 快播完時拉了進度
    edge: Option<Instant>,
    /// 接著又刪掉緊接著的那首：它可能已經在播那首，就跟著停了
    cut: Option<Instant>,
    /// 看到它好好在播時，它說播過幾首
    mark: u32,
    /// 一下子跳過好幾首時，回到這一首再試過一次了
    retried: Option<i64>,
    /// 斷線之前到現在，它又開始播了幾首
    since: u32,
    bad: HashMap<i64, Bad>,
    base: Option<String>,
    /// 最後一次調音量
    turned: Option<Instant>,
    /// 從什麼時候開始等它出聲
    waited: Option<Instant>,
}

impl Deck {
    async fn run(mut self) {
        loop {
            let Some(me) = self.me.upgrade() else { return };
            let Some(wake) = me.st().far.as_ref().map(|f| f.wake.clone()) else { return };
            let rest = if self.p.is_none() {
                self.join(&me).await;
                if self.p.is_some() { Duration::ZERO } else { self.pace.back[self.tries.min(self.pace.back.len()) - 1] }
            } else {
                match self.turn(&me).await {
                    Ok(true) => Duration::ZERO,
                    // 沒有在播的時候問得疏一點
                    Ok(false) => (self.pace.tick * if me.st().live { 1 } else { 5 }).saturating_sub(self.last.map_or(Duration::ZERO, |t| t.elapsed())),
                    Err(e) => {
                        self.trouble(&me, &e);
                        if self.p.is_none() { Duration::ZERO } else { self.pace.tick }
                    }
                }
            };
            let playing = { let s = me.st(); s.live && !s.paused && s.far.as_ref().is_some_and(|f| f.link == Link::On || f.since.elapsed() < self.pace.late) };
            self.src.awake(playing);
            drop(me);
            if rest.is_zero() {
                tokio::task::yield_now().await;
                continue;
            }
            // 連不到時位置照樣往前走
            let end = Instant::now() + rest;
            while Instant::now() < end {
                let left = end.saturating_duration_since(Instant::now()).min(self.pace.tick);
                tokio::select! {
                    () = wake.notified() => break,
                    () = sleep(left) => {}
                }
                if self.p.is_none() {
                    let Some(me) = self.me.upgrade() else { return };
                    self.drift(&me);
                }
            }
        }
    }

    fn note(&self, me: &Player, kind: &'static str, n: f64) {
        let (nth, pos) = { let s = me.st(); (s.index, s.pos) };
        me.far.note(Event { at: crate::library::now(), kind, nth, pos: round2(pos), n: round2(n) });
    }

    /// 說話時出的事。連不到就等一下再接，其他的下次再試。
    fn trouble(&mut self, me: &Player, e: &Error) {
        if *e == Error::Timeout {
            self.note(me, "timeout", 0.0);
        }
        // HTTP 的錯誤多半是它正在重開
        if !e.lost() && !matches!(e, Error::Http(_)) {
            if lock(&me.far.log).back().is_none_or(|l| l.kind != "odd") {
                self.note(me, "odd", e.code().map_or(0.0, f64::from));
            }
            return;
        }
        (self.p, self.tries, self.told, self.renew, self.gap) = (None, 0, false, true, true);
        (self.halted, self.guard) = (None, None);
        {
            let mut s = me.st();
            let paused = s.paused;
            if let Some(f) = &mut s.far {
                f.link = Link::Lost;
                (f.turn, f.nudge) = (None, None);
                // 播著的時候拉的沒有送到，歌照原本的走；暫停時拉的還留著
                if !paused {
                    f.seek = None;
                    f.seen = f.seen.or(f.before);
                }
            }
        }
        self.note(me, "lost", 0.0);
    }

    /// 連不到的時候：位置照時間走，等太久就說。
    fn drift(&mut self, me: &Player) {
        let (mut tell, mut parked) = (false, false);
        {
            let mut s = me.st();
            let to = s.guess(self.pace.rate);
            let s = &mut *s;
            let Some(f) = &mut s.far else { return };
            if s.live && !s.paused && f.act.is_none() && f.seen.is_some() {
                s.pos = if s.dur > 0.0 { to.min(s.dur) } else { to };
            }
            if !self.told && f.link == Link::Lost && f.since.elapsed() >= BLINK {
                (self.told, tell) = (true, true);
            }
            // 按了播放卻一直連不到：算了，不要很久以後突然出聲
            if f.since.elapsed() > self.pace.hope && matches!(f.act, Some(Act::Start { at, .. }) if at.elapsed() > self.pace.hope) {
                f.act = None;
                s.park();
                s.error = Some(NOBODY.into());
                parked = true;
            }
        }
        if tell {
            crate::log("播放機斷線了，正在接回");
        }
        if tell || parked {
            me.host.changed(false);
        }
    }

    /// 找到它、連上。
    async fn join(&mut self, me: &Arc<Player>) {
        self.tries += 1;
        // 只接回原本的位址；埠可以換。別的位址說自己是它時等使用者確認，不能自己把佇列交出去
        let Some((id, Some(url))) = me.st().far.as_ref().map(|f| (f.id.clone(), f.url.as_deref().and_then(lumin::http::Url::parse))) else { return };
        let search = self.pace.search.clone();
        let was = me.far.moved(&id);
        let mut find = pin!(me.far.back(&id, &url, &search));
        let found = loop {
            tokio::select! {
                d = &mut find => break d,
                () = sleep(self.pace.tick) => self.drift(me),
            }
        };
        self.drift(me);
        let old = me.far.barred();
        me.far.check(found.is_none()).await;
        if old != me.far.barred() {
            me.host.changed(false);
        }
        let Some(d) = found else {
            if me.far.moved(&id) != was {
                me.host.changed(false);
            }
            return;
        };
        let (ip, name, url) = (d.ip, d.name.clone(), place(&d));
        let mut p = lumin::Player::new(d).wait(self.pace.wait);
        p.remote = self.pace.remote;
        // 只問，不改任何東西
        let ask = async {
            let max = match p.tracks_max().await { Err(e) if e.lost() => return Err(e), r => r.unwrap_or(1000) };
            let formats = match p.formats().await { Err(e) if e.lost() => return Err(e), r => r.unwrap_or_default() };
            let vol = if p.has("Volume") {
                let top = match p.volume_range().await { Err(e) if e.lost() => return Err(e), r => r.map_or(100, |r| r.max) };
                p.volume().await.ok().map(|v| (v, top)).filter(|v| v.1 > 0)
            } else {
                None
            };
            Ok((max, formats, vol))
        };
        let Ok((max, formats, vol)) = ask.await else { return };
        if let Err(e) = self.src.open(ip, formats).await {
            crate::log(&format!("沒辦法給播放機音檔：{e}"));
            me.st().error = Some(e);
        }
        self.max = max;
        let gone = {
            let mut s = me.st();
            let Some(f) = &mut s.far else { return };
            let gone = (f.link == Link::Lost).then(|| f.since.elapsed().as_secs_f64());
            (f.link, f.p, f.name, f.url, f.vol) = (Link::On, Some(p.clone()), name, Some(url), vol);
            gone
        };
        match gone {
            Some(n) => {
                self.back = Some(Instant::now());
                self.note(me, "back", n);
                if self.told {
                    crate::log("播放機接回來了");
                }
            }
            None => self.note(me, "on", 0.0),
        }
        (self.p, self.tries, self.last, self.turned) = (Some(p), 0, None, None);
        me.host.changed(false);
    }

    /// 一輪：先做使用者要的，再看狀態，再補清單。回傳還有沒有事要接著做。
    async fn turn(&mut self, me: &Arc<Player>) -> Said<bool> {
        if self.renew {
            // 斷過線：編號可能都換過了，先認一次。剛改過的要等它自己先更新
            let rest = self.edited.map_or(Duration::ZERO, |t| self.pace.lag.saturating_sub(t.elapsed()));
            sleep(rest).await;
            self.check(me, true).await?;
            self.renew = false;
        } else if !self.ready {
            self.adopt(me).await?;
        }
        self.ready = true;
        self.orders(me).await?;
        if self.last.is_none_or(|t| t.elapsed() >= self.pace.tick) {
            self.last = Some(Instant::now());
            self.look(me).await?;
            if self.renew {
                return Ok(true);
            }
            if me.st().far.as_ref().is_some_and(|f| f.act.is_some()) {
                return Ok(true);
            }
        }
        self.sync(me).await
    }

    /// 做到一半使用者又要別的，就不等了。
    async fn unless<T>(&self, me: &Player, f: impl Future<Output = T>) -> Option<T> {
        let mut f = pin!(f);
        let wake = me.st().far.as_ref()?.wake.clone();
        loop {
            tokio::select! {
                r = &mut f => return Some(r),
                () = wake.notified() => {
                    let s = me.st();
                    if s.far.as_ref().is_none_or(|f| f.urgent(s.paused)) {
                        return None;
                    }
                }
            }
        }
    }

    fn urgent(&self, me: &Player) -> bool {
        let s = me.st();
        s.far.as_ref().is_none_or(|f| f.urgent(s.paused))
    }

    // ---- 使用者要的 ----

    async fn orders(&mut self, me: &Arc<Player>) -> Said<()> {
        let Some(p) = self.p.clone() else { return Ok(()) };
        loop {
            // 音量先做：它出事時，其他要做的還留著
            let turn = me.st().far.as_mut().and_then(|f| f.turn.take());
            if let Some(v) = turn {
                self.turned = Some(Instant::now());
                // 靜音著直接調，有的播放機之後的靜音會失靈
                let mute = me.st().far.as_ref().is_some_and(|f| f.mute);
                let r = if mute { p.set_mute(false).await } else { Ok(()) };
                if let Err(e) = r.and(p.set_volume(v).await) {
                    if e.lost() {
                        return Err(e);
                    }
                }
                continue;
            }
            if me.st().far.as_ref().is_some_and(|f| f.nudge.is_some()) {
                self.nudge(me, &p).await?;
                continue;
            }
            let (act, pause, seek) = {
                let mut s = me.st();
                let paused = s.paused;
                let Some(f) = &mut s.far else { return Ok(()) };
                let act = f.act.take();
                let pause = if act.is_none() { f.pause.take() } else { None };
                (act, pause, if act.is_none() && pause.is_none() && !paused { f.seek.take() } else { None })
            };
            if let Some(a) = act {
                if let Err(e) = self.act(me, a).await {
                    let mut s = me.st();
                    let s = &mut *s;
                    let Some(f) = s.far.as_mut().filter(|f| f.act.is_none()) else { return Err(e) };
                    match a {
                        // 它有回答但不肯，試了一陣子還是一樣：停下來說清楚
                        Act::Start { at, .. } if !e.lost() && at.elapsed() > self.pace.hope => {
                            s.park();
                            s.error = Some(CANNOT.into());
                        }
                        Act::Start { .. } => f.act = Some(a),
                        _ if e.lost() => f.act = Some(a),
                        _ => {}
                    }
                    return Err(e);
                }
            } else if let Some(on) = pause {
                let r = if on { p.pause().await } else { self.resume(me, &p).await };
                match r {
                    Err(e) if e.lost() => {
                        let mut s = me.st();
                        let still = s.paused == on;
                        // 這中間又按了別的，就不再送
                        if let Some(f) = s.far.as_mut().filter(|f| still && f.pause.is_none() && f.act.is_none()) {
                            f.pause = Some(on);
                        }
                        return Err(e);
                    }
                    _ => {}
                }
                if on {
                    self.guard = Guard::new(Want::Pause);
                }
            } else if let Some(t) = seek {
                if self.near_end(me) {
                    self.edge = Some(Instant::now());
                }
                if self.passed(me, &p).await? {
                    // 畫面上這首剛播完、它已經換到下一首：回到使用者看到的那首
                    let mut s = me.st();
                    let s = &mut *s;
                    s.base = (t, s.done());
                    if let Some(f) = s.far.as_mut().filter(|f| f.act.is_none()) {
                        f.act = Some(Act::Start { pos: f.seek.take().unwrap_or(t), at: Instant::now(), auto: true });
                    }
                    continue;
                }
                self.reach(me, &p, t).await?;
            } else {
                return Ok(());
            }
        }
    }

    /// 從它現在的音量加減。
    async fn nudge(&mut self, me: &Player, p: &lumin::Player) -> Said<()> {
        // 剛送過的，問到的可能還是之前的；靜音著的可能說 0
        let fresh = self.turned.is_none_or(|t| t.elapsed() > self.pace.lag);
        let known = me.st().far.as_ref().is_some_and(|f| f.mute);
        let mute = if fresh { match p.mute().await { Err(e) if e.lost() => return Err(e), r => r.unwrap_or(known) } } else { known };
        let now = if fresh && !mute { match p.volume().await { Err(e) if e.lost() => return Err(e), r => r.ok() } } else { None };
        let to = {
            let mut s = me.st();
            let Some(f) = &mut s.far else { return Ok(()) };
            let Some(by) = f.nudge.take().filter(|b| *b != 0.0) else { return Ok(()) };
            let Some((v, max)) = &mut f.vol else { return Ok(()) };
            // 上限很小的，一次至少一格
            let step = by.signum() * (by.abs() / 100.0 * f64::from(*max)).max(1.0);
            *v = (f64::from(now.unwrap_or(*v)) + step).round().clamp(0.0, f64::from(*max)) as u32;
            *v
        };
        self.turned = Some(Instant::now());
        if mute {
            match p.set_mute(false).await { Err(e) if e.lost() => return Err(e), _ => {} }
        }
        match p.set_volume(to).await { Err(e) if e.lost() => return Err(e), _ => {} }
        me.host.changed(false);
        Ok(())
    }

    /// 從暫停繼續。它已經停了的話，從原來的位置重新開始。
    async fn resume(&mut self, me: &Arc<Player>, p: &lumin::Player) -> Said<()> {
        if p.status().await?.transport == Transport::Stopped {
            let mut s = me.st();
            let (pos, done) = (s.pos, s.done());
            s.base = (pos, done);
            if let Some(f) = s.far.as_mut().filter(|f| f.act.is_none()) {
                f.act = Some(Act::Start { pos, at: Instant::now(), auto: false });
                f.seek = None;
            }
            return Ok(());
        }
        p.play().await?;
        self.guard = Guard::new(Want::Resume);
        Ok(())
    }

    async fn act(&mut self, me: &Arc<Player>, a: Act) -> Said<()> {
        let Some(p) = self.p.clone() else { return Ok(()) };
        let soft = |r: Said<()>| match r { Err(e) if e.lost() => Err(e), _ => Ok(()) };
        if let Act::Start { pos, at, auto } = a {
            return self.start(me, &p, pos, at, auto).await;
        }
        let mine = me.st().far.as_ref().is_some_and(|f| f.mine);
        if !mine {
            return Ok(());
        }
        // 正在播別人的就不要動
        let st = p.status().await?;
        let ours = st.id.is_none_or(|id| me.st().far.as_ref().is_some_and(|f| f.ours(id)));
        // 剛叫它播我們的，問到的還是之前的，不算
        if !ours && st.transport != Transport::Stopped && self.guard.is_none_or(|g| g.at.elapsed() >= self.pace.lag) {
            return Ok(());
        }
        soft(p.stop().await)?;
        if let Some(f) = &mut me.st().far {
            f.loud = false;
        }
        self.guard = Guard::new(Want::Quiet);
        match a {
            Act::Clear => {
                soft(p.delete_all().await)?;
                self.edited = Some(Instant::now());
                let mut s = me.st();
                s.entry.clear();
                if let Some(f) = &mut s.far {
                    f.wipe();
                }
            }
            // 停下來、待機之間有人拿去用就算了
            Act::Rest if p.on_playlist().await != Ok(false) => {
                self.note(me, "rest", 0.0);
                let r = p.power(false).await;
                if r.as_ref().is_err_and(Error::lost) {
                    // 有的一待機就不回答了，不用再試
                    crate::log("叫播放機待機之後它沒有回答");
                }
                if let (true, Some(f)) = (r.is_ok(), &mut me.st().far) {
                    f.why = Some("standby");
                }
            }
            _ => {}
        }
        me.host.changed(false);
        Ok(())
    }

    /// 從 `pos` 秒播佇列現在這首；清單其他的之後再補。
    async fn start(&mut self, me: &Arc<Player>, p: &lumin::Player, pos: f64, asked: Instant, auto: bool) -> Said<()> {
        self.halted = None;
        if p.has("Product") {
            match p.standby().await {
                Ok(true) if auto => return self.leave(me, "standby"),
                Ok(true) => {
                    self.note(me, "wake", 0.0);
                    if let Err(e) = p.power(true).await {
                        if e.lost() {
                            return Err(e);
                        }
                        me.st().error = Some(DEAF.into());
                        return self.leave(me, "standby");
                    }
                }
                Err(e) if e.lost() => return Err(e),
                _ => {}
            }
            if auto {
                // 自己接著播的，不能把別人正在聽的來源切掉
                match p.on_playlist().await {
                    Ok(false) => return self.leave(me, "source"),
                    Err(e) if e.lost() => return Err(e),
                    _ => {}
                }
            } else {
                match p.use_playlist().await {
                    Ok(true) => {
                        // 切回來時它可能自己接著播，編號也可能換過
                        let _ = p.stop().await;
                        sleep(self.pace.lag).await;
                        if me.st().far.as_ref().is_some_and(|f| f.mine) {
                            self.starting = Some(auto);
                            let r = self.check(me, true).await;
                            self.starting = None;
                            r?;
                        }
                    }
                    Err(e) if e.lost() => return Err(e),
                    _ => {}
                }
            }
        }
        if !me.st().far.as_ref().is_some_and(|f| f.mine) {
            // 第一次按播放才接手：關掉它自己的重複與隨機，換掉清單
            for r in [p.set_repeat(false).await, p.set_shuffle(false).await] {
                if let Err(e) = r {
                    if e.lost() {
                        return Err(e);
                    }
                }
            }
            p.delete_all().await?;
            self.edited = Some(Instant::now());
            let mut s = me.st();
            s.entry.clear();
            let Some(f) = &mut s.far else { return Ok(()) };
            f.wipe();
            f.mine = true;
        }
        // 別人可能剛清掉、換過清單，還沒輪到比對
        if !self.unsure && self.edited.is_none_or(|t| t.elapsed() >= self.pace.lag) {
            self.unsure = match p.ids().await {
                Err(e) if e.lost() => return Err(e),
                r => r.is_ok_and(|(_, ids)| me.st().far.as_ref().is_some_and(|f| !f.list.iter().map(|x| x.eid).eq(ids))),
            };
        }
        if self.unsure {
            // 認過清單再重來：可能已經被別人換掉了
            if let Some(f) = &mut me.st().far {
                f.act.get_or_insert(Act::Start { pos, at: asked, auto });
            }
            return self.settle(me).await;
        }
        let Some((i, id)) = ({ let s = me.st(); s.current().map(|id| (s.index, id)) }) else { return Ok(()) };
        self.base = self.src.base();
        if let Some(f) = &mut me.st().far {
            f.since = Instant::now();
        }
        // 在清單裡的也要看：檔案現在讀不到，播放機拿不到就會一路跳過去
        let song = match self.song(me, id).await {
            None => return self.again(me, pos, asked, auto),
            Some(Ok(s)) => s,
            Some(Err(Miss::Gone(why))) => return self.hold(me, p, why, pos, asked).await,
            Some(Err(Miss::Bad(why))) => {
                self.note(me, "file", 0.0);
                return self.skip(me, why);
            }
        };
        self.holds = 0;
        // 已經在清單裡的直接跳過去
        let (have, after) = {
            let s = me.st();
            let Some(f) = &s.far else { return Ok(()) };
            let fits = |x: &&Item| x.id == id && x.guest.is_none() && !x.doomed && x.url == song.track.url;
            let have = f.list.iter().filter(fits).find(|x| s.entry.get(&x.eid.into()) == Some(&i)).or_else(|| f.list.iter().find(fits)).map(|x| x.eid);
            (have, f.at.filter(|e| f.list.iter().any(|x| x.eid == *e)).unwrap_or(0))
        };
        let eid = match have {
            Some(eid) => eid,
            None => match self.put(me, p, after, i, id, song).await? {
                Some(Ok(eid)) => eid,
                Some(Err(why)) => return self.skip(me, why),
                None => return self.again(me, pos, asked, auto),
            },
        };
        if me.st().far.as_ref().is_some_and(|f| f.pause == Some(true)) {
            return self.again(me, pos, asked, auto);
        }
        if self.newer(me) {
            return Ok(());
        }
        if let Some(f) = &mut me.st().far {
            f.loud = true;
        }
        if let Err(e) = p.seek_id(eid).await {
            if e.lost() {
                return Err(e);
            }
            // 多半是別人剛刪掉：清單重新認過再試一次。問到的可能還是舊的，不是剛放進去的就不信
            let gone = have.is_some() || !p.ids().await?.1.contains(&eid);
            if gone {
                (self.odd, self.unsure, self.edited) = (0, true, Some(Instant::now()));
                let mut s = me.st();
                s.entry.remove(&eid.into());
                if let Some(f) = &mut s.far {
                    f.list.retain(|x| x.eid != eid);
                    if f.act.is_none() {
                        f.act = Some(Act::Start { pos, at: Instant::now(), auto });
                    }
                }
                return Ok(());
            }
            return self.skip(me, self.why());
        }
        self.guard = Guard::new(Want::Play(eid, 0.0));
        (self.began, self.waited, self.gap, self.reborn, self.pressed, self.mark) = (false, Some(Instant::now()), false, false, None, self.tracks + 1);
        {
            let mut s = me.st();
            let s = &mut *s;
            let same = s.current() == Some(id);
            let Some(f) = &mut s.far else { return Ok(()) };
            f.at = Some(eid);
            if f.act.is_some() || !same {
                return Ok(());
            }
            s.entry.insert(eid.into(), s.index);
            (s.on, s.counted) = (Some(eid.into()), s.base.1);
            s.dur = f.list.iter().find(|x| x.eid == eid).map_or(0.0, |x| x.dur);
            f.heard = (Instant::now(), if auto { pos.min(f.most()) } else { pos });
            (f.dirty, f.details, f.seen, f.why) = (true, None, Some((Instant::now(), 0.0, false)), None);
        }
        self.src.ahead(std::iter::once(id).chain(me.plan(2, &self.bad).into_iter().map(|x| x.1)).collect());
        me.host.changed(true);
        if pos > 0.5 { self.reach(me, p, pos).await } else { Ok(()) }
    }

    /// 還沒開始播就有別的事（調音量、拉進度……）：先做，再重來一次。按的是暫停就不播了。
    fn again(&self, me: &Player, mut pos: f64, asked: Instant, auto: bool) -> Said<()> {
        let mut s = me.st();
        let s = &mut *s;
        let Some(f) = s.far.as_mut().filter(|f| f.act.is_none()) else { return Ok(()) };
        // 這時候拉的進度是要從那裡開始播
        pos = f.seek.take().unwrap_or(pos);
        if f.pause == Some(true) {
            f.hush();
            f.act = Some(Act::Park);
            s.pos = pos;
            s.park();
        } else {
            f.act = Some(Act::Start { pos, at: asked, auto });
        }
        Ok(())
    }

    /// 整個資料夾連不到：停在這首，隔越來越久再試，回來就從這裡接著播。太久就算了，不會之後突然出聲。
    async fn hold(&mut self, me: &Arc<Player>, p: &lumin::Player, why: String, pos: f64, asked: Instant) -> Said<()> {
        if self.holds == 0 {
            self.note(me, "folder", 0.0);
            // 還在播清單裡別的就停下
            match p.stop().await { Err(e) if e.lost() => return Err(e), _ => {} }
        }
        let wait = self.pace.back[self.holds.min(self.pace.back.len() - 1)];
        self.holds += 1;
        let late = asked.elapsed() >= self.pace.late;
        {
            let mut s = me.st();
            let s = &mut *s;
            let Some(f) = &mut s.far else { return Ok(()) };
            f.why = Some("folder");
            if f.act.is_some() {
                return Ok(());
            }
            if late || f.pause == Some(true) {
                f.hush();
                s.park();
                self.holds = 0;
            } else {
                f.act = Some(Act::Start { pos, at: asked, auto: true });
                s.slow = true;
            }
            s.error = Some(why);
        }
        me.host.changed(false);
        if !late {
            // 這中間按了什麼就先做
            let wake = me.st().far.as_ref().map(|f| f.wake.clone());
            if let Some(w) = wake {
                let _ = timeout(wait, w.notified()).await;
            }
        }
        Ok(())
    }

    /// 問一首的檔案。說是這一首壞了的，再問一次才信：資料夾可能剛好在檢查到一半時回來。`None` 是中途有別的事。
    async fn song(&self, me: &Player, id: i64) -> Option<std::result::Result<Song, Miss>> {
        match self.unless(me, self.src.song(id)).await? {
            Err(Miss::Bad(_)) => self.unless(me, self.src.song(id)).await,
            r => Some(r),
        }
    }

    /// 它已經自己換到清單裡的別首，還沒輪到我們看到。
    async fn passed(&self, me: &Player, p: &lumin::Player) -> Said<bool> {
        if self.guard.is_some() {
            return Ok(false); // 剛叫它播的，問到的可能還是之前的
        }
        let id = match p.id().await { Err(e) if e.lost() => return Err(e), r => r.ok().flatten() };
        let s = me.st();
        Ok(id.is_some_and(|id| s.on.is_some_and(|on| on != i64::from(id)) && s.far.as_ref().is_some_and(|f| f.list.iter().any(|x| x.eid == id && !x.doomed))))
    }

    /// 這首差不多播完了；它說的狀態慢一點的話，可能已經在播下一首
    fn near_end(&self, me: &Player) -> bool {
        let s = me.st();
        let Some((at, pos, on)) = s.far.as_ref().and_then(|f| f.seen.or(f.before)) else { return false };
        on && s.dur > 0.0 && pos + (at.elapsed() + self.pace.lag).as_secs_f64() * self.pace.rate + 1.0 >= s.dur
    }

    /// 有更新的指令，現在做的不用了
    fn newer(&self, me: &Player) -> bool {
        me.st().far.as_ref().is_none_or(|f| f.act.is_some())
    }

    /// 跳到第幾秒。剛叫它播的時候還不能跳，等它開始。
    async fn reach(&mut self, me: &Arc<Player>, p: &lumin::Player, t: f64) -> Said<()> {
        let (start, had) = (Instant::now(), self.began);
        let end = start + Duration::from_secs(15);
        // 還不知道多長時拉的，不能拉過頭
        let dur = me.st().dur;
        let t = if dur > 1.0 { t.min(dur - 1.0) } else { t };
        loop {
            // 停著的時候有的會說好卻沒有動
            let Some(on) = self.unless(me, p.transport()).await else { return self.later(me, t) };
            let on = !matches!(on?, Transport::Stopped);
            if !on && had {
                // 已經播完或停了，不是還沒開始
                return Ok(());
            }
            self.began |= on;
            let r = if on { p.seek(t as u32).await } else { Ok(()) };
            match r {
                Ok(()) if on => break,
                Err(e) if e.lost() => return Err(e),
                _ if Instant::now() > end => return Ok(()),
                _ => {}
            }
            // 多半馬上就開始；還沒有的話不要一直問
            let wait = Duration::from_millis(if start.elapsed() < Duration::from_secs(1) { 100 } else { 500 });
            if self.unless(me, sleep(wait)).await.is_none() {
                return self.later(me, t);
            }
        }
        let mut s = me.st();
        let s = &mut *s;
        let Some(f) = &mut s.far else { return Ok(()) };
        if f.act.is_none() && f.seek.is_none() {
            (s.pos, f.seen) = (t.floor(), Some((Instant::now(), t.floor(), !s.paused)));
            self.guard = f.at.and_then(|e| Guard::new(Want::Play(e, t.floor())));
        }
        Ok(())
    }

    /// 還沒跳過去就有別的事：做完再跳。
    fn later(&self, me: &Player, t: f64) -> Said<()> {
        let mut s = me.st();
        if let Some(f) = s.far.as_mut().filter(|f| f.act.is_none() && f.seek.is_none()) {
            f.seek = Some(t);
            s.pos = t;
        }
        Ok(())
    }

    /// 放一首進清單。`Some(Err)` 是放不進去的原因，`None` 是中途有別的事要做。
    async fn add(&mut self, me: &Arc<Player>, p: &lumin::Player, after: u32, i: i64, id: i64) -> Said<Option<std::result::Result<u32, String>>> {
        let song = match self.song(me, id).await {
            None => return Ok(None),
            Some(Ok(s)) => s,
            Some(Err(e)) => {
                let (why, gone) = match e { Miss::Bad(e) => (e, false), Miss::Gone(e) => (e, true) };
                if !gone {
                    self.note(me, "file", 0.0);
                }
                self.bad.insert(id, Bad { at: Instant::now(), why: why.clone(), gone });
                return Ok(Some(Err(why)));
            }
        };
        self.put(me, p, after, i, id, song).await
    }

    async fn put(&mut self, me: &Arc<Player>, p: &lumin::Player, after: u32, i: i64, id: i64, song: Song) -> Said<Option<std::result::Result<u32, String>>> {
        let mut item = Item { eid: 0, id, url: song.track.url.clone(), dur: song.track.seconds.unwrap_or(0.0), sent: song.sent, guest: None, doomed: false };
        let r = p.insert(after, &song.track.url, &song.track.didl()).await;
        self.edited = Some(Instant::now());
        match r {
            Ok(eid) => {
                self.astray = 0;
                item.eid = eid;
                let mut s = me.st();
                let s = &mut *s;
                let Some(f) = &mut s.far else { return Ok(None) };
                let at = f.list.iter().position(|x| x.eid == after).map_or(if after == 0 { 0 } else { f.list.len() }, |k| k + 1);
                f.list.insert(at, item);
                if s.queue.get(i as usize) == Some(&id) {
                    s.entry.insert(eid.into(), i);
                }
                self.bad.remove(&id);
                Ok(Some(Ok(eid)))
            }
            Err(e) if e.lost() => {
                (self.unsure, self.tried) = (true, Some(item));
                Err(e)
            }
            Err(e) => {
                // 前面那首剛被別人拿掉（800），也不是這首歌的問題：清單重新認過再放
                let astray = after != 0 && self.astray < 3 && (e.code() == Some(800) || match p.ids().await { Err(e) if e.lost() => return Err(e), r => r.is_ok_and(|x| !x.1.contains(&after)) });
                self.astray = if astray { self.astray + 1 } else { 0 };
                if astray {
                    self.unsure = true;
                    return Ok(None);
                }
                // 清單滿了不是這首歌的問題
                let n = me.st().far.as_ref().map_or(0, |f| f.list.len()) as u32;
                match p.tracks_max().await {
                    Ok(max) if n >= max => {
                        self.max = max.max(2);
                        return Ok(None);
                    }
                    Err(e) if e.lost() => return Err(e),
                    _ => {}
                }
                self.note(me, "reject", e.code().map_or(0.0, f64::from));
                self.bad.insert(id, Bad { at: Instant::now(), why: REFUSED.into(), gone: false });
                Ok(Some(Err(REFUSED.into())))
            }
        }
    }

    /// 播不了的原因。
    fn why(&self) -> String {
        if self.src.asked() == Some(0) { FIREWALL } else { CANNOT }.into()
    }

    /// 這首放不進去：換下一首，連續太多就停。
    fn skip(&mut self, me: &Player, why: String) -> Said<()> {
        let nth = me.st().index;
        // 我們自己就拿不出來的，播放機根本沒來要過：停下來時照實說，不能說成防火牆擋住
        let own = Some(why.clone()).filter(|w| ![FIREWALL, CANNOT, REFUSED].contains(&&**w));
        me.plan(1, &self.bad); // 只播完這張時，要先知道下一首是不是同一張
        let locked = locked(&why);
        let (fails, round) = {
            let mut s = me.st();
            let s = &mut *s;
            if locked { s.skipped += 1 } else { s.fails += 1 }
            s.error = Some(why);
            next(s, me.far.rest());
            if let Some(f) = s.far.as_mut().filter(|f| f.act.is_none()) {
                // 沒有下一首了，前一首可能還在響
                f.act = Some(Act::Park);
            }
            // 每一首都解不開，繞了一圈
            (s.fails, locked && (s.repeat == "one" || i64::from(s.skipped) >= s.len()))
        };
        // 每一首都是自己拿不出來的才算：夾著播放機來不了的，還是防火牆的問題
        if !locked {
            self.own = if own.is_none() { 0 } else if fails <= 1 { 1 } else { self.own + 1 };
        }
        me.far.note(Event { at: crate::library::now(), kind: "failed", nth, pos: 0.0, n: f64::from(fails) });
        if fails >= FAILS || round {
            self.give_up(me);
            if let Some(why) = own.filter(|_| round || self.own >= fails) {
                me.st().error = Some(why);
            }
        }
        me.host.changed(true);
        Ok(())
    }

    fn give_up(&mut self, me: &Player) {
        self.note(me, "gaveup", 0.0);
        let mut s = me.st();
        s.error = Some(if self.src.asked() == Some(0) { FIREWALL } else { MANY }.into());
        s.on = None;
        if let Some(f) = &mut s.far {
            f.hush();
            (f.act, f.why) = (Some(Act::Park), Some("failed"));
        }
    }

    /// 讓出來：不再動它，位置記著，按播放才拿回來。
    fn leave(&mut self, me: &Player, why: &'static str) -> Said<()> {
        self.note(me, if why == "standby" { "stopped" } else { why }, 0.0);
        {
            let mut s = me.st();
            s.park();
            let Some(f) = &mut s.far else { return Ok(()) };
            f.hush();
            f.why = Some(why);
            f.mine &= why == "standby" || why == "stopped";
        }
        (self.guard, self.halted, self.waited) = (None, None, None);
        me.host.changed(true);
        Ok(())
    }

    // ---- 看狀態 ----

    async fn look(&mut self, me: &Arc<Player>) -> Said<()> {
        let Some(p) = self.p.clone() else { return Ok(()) };
        self.beat += 1;
        // 算到問的那一刻：回答可能要等一下，歌一直在走
        let now = Instant::now();
        let Some(st) = self.unless(me, p.status()).await.transpose()? else { return Ok(()) };
        self.since = if self.gap { self.since + st.tracks.saturating_sub(self.tracks) } else { 0 };
        self.ago = self.glance.replace(now).map_or(Duration::ZERO, |t| now.duration_since(t));
        if st.tracks < self.tracks {
            // 重開得很快，沒有發現斷線；清單也要重新認
            (self.renew, self.gap, self.reborn) = (true, true, true);
        }
        self.tracks = st.tracks;
        if self.renew {
            return Ok(());
        }
        if p.has("Volume") {
            let old = me.st().far.as_ref().map(|f| (f.vol, f.mute));
            let mute = matches!(p.mute().await, Ok(true));
            let v = p.volume().await;
            if let Err(e) = &v {
                if e.lost() {
                    return Err(e.clone());
                }
            }
            let mut s = me.st();
            if let Some(f) = s.far.as_mut().filter(|f| f.turn.is_none() && self.turned.is_none_or(|t| t.elapsed() > self.pace.lag)) {
                f.mute = mute;
                // 靜音時有的說 0，不是真的音量
                if let (Ok(v), Some(vol), false) = (v, &mut f.vol, mute) {
                    vol.0 = v;
                }
            }
            let now = s.far.as_ref().map(|f| (f.vol, f.mute));
            drop(s);
            if now != old {
                me.host.changed(false);
            }
        }
        if me.st().sleep == Some(Sleep::Album) {
            me.plan(1, &self.bad);
        }
        let mut news = News::default();
        let todo = {
            let mut s = me.st();
            if let Some(f) = &mut s.far {
                f.since = Instant::now();
            }
            self.read(me, &mut s, &st, now, &mut news)
        };
        for id in news.played {
            me.host.played(id);
        }
        if let Some(q) = news.changed {
            me.host.changed(q);
        }
        match todo {
            Todo::Nothing => {}
            // 剛改過清單的，問到的可能還是之前的樣子：下一次再看，不然會以為別人刪了、加了
            Todo::Check if self.edited.is_some_and(|t| t.elapsed() < self.pace.lag) => {}
            Todo::Check => self.check(me, false).await?,
            Todo::GiveUp => self.give_up(me),
            Todo::Ask { i, pos, done, missed, leap } => {
                let gone = self.gone(me, i, pos, done).await;
                if !gone && leap {
                    // 檔案明明都在：網路、資料夾閃了一下，它就一路跳過去了。回到第一首沒播到的再試一次，還是不行才算
                    if !self.newer(me) {
                        self.retried = me.at(i);
                        self.note(me, "resume", 0.0);
                        self.back_to(me, i, pos, done, None);
                    }
                } else if !gone && !missed.is_empty() && p.shuffle().await == Ok(true) {
                    // 它沒有數開始過幾首，但開著隨機
                    let mut s = me.st();
                    s.fails = s.fails.saturating_sub(missed.len() as u32);
                } else if !gone && !missed.is_empty() {
                    let many = {
                        let mut s = me.st();
                        let s = &mut *s;
                        let before = s.fails.saturating_sub(missed.len() as u32);
                        for (n, j) in missed.iter().enumerate() {
                            me.far.note(Event { at: crate::library::now(), kind: "failed", nth: *j, pos: 0.0, n: f64::from(before) + n as f64 + 1.0 });
                        }
                        s.error = Some(self.why());
                        let many = s.fails >= FAILS && s.far.as_ref().is_some_and(|f| f.act.is_none());
                        if many {
                            s.check_end();
                        }
                        many
                    };
                    if many {
                        self.give_up(me);
                    }
                    me.host.changed(true);
                }
            }
            Todo::Why => {
                let asleep = p.has("Product") && p.standby().await == Ok(true);
                let away = p.has("Product") && p.on_playlist().await == Ok(false);
                let (i, pos, done) = { let s = me.st(); (s.index, s.pos, s.done()) };
                // 停下之前自己一首一首跳過了好幾首：一樣是拿不到檔案，不是有人按停
                let ran = self.tracks > self.mark + 1 + (self.ago.as_secs_f64() * 4.0) as u32;
                if !asleep && !away && self.gone(me, i, pos, done).await {
                    // 播到一半檔案的資料夾斷了，不是有人按停
                } else if !asleep && !away && ran && !self.newer(me) && me.at(i).is_some_and(|id| self.retried.replace(id) != Some(id)) {
                    self.note(me, "resume", 0.0);
                    self.back_to(me, i, pos, done, None);
                } else if !self.newer(me) {
                    self.leave(me, if asleep { "standby" } else if away { "source" } else { "stopped" })?;
                }
            }
        }
        let (mine, live, have) = { let s = me.st(); s.far.as_ref().map_or((false, false, true), |f| (f.mine, s.live, f.details.as_ref().is_some_and(|d| d.rate > 0))) };
        if live && st.transport != Transport::Stopped && self.guard.is_none() && (!have || self.beat.is_multiple_of(10)) {
            if let Ok(d) = p.details().await {
                let mut s = me.st();
                if let Some(f) = s.far.as_mut().filter(|f| f.details.as_ref() != Some(&d)) {
                    f.details = Some(d);
                    drop(s);
                    me.host.changed(false);
                }
            }
        }
        // 電腦換了位址，給過的網址都不能用了
        let base = self.src.base();
        if base.is_some() && base != self.base {
            if self.base.is_some() {
                self.note(me, "base", 0.0);
            }
            self.base = base;
            me.far_dirty();
        }
        if !self.bad.is_empty() && self.beat.is_multiple_of(10) {
            self.bad.retain(|_, b| b.at.elapsed() < Duration::from_secs(600));
            me.far_dirty();
        }
        if mine && live {
            self.renew_next(me).await;
        }
        if mine {
            if self.beat.is_multiple_of(3) || self.odd > 0 {
                self.compare(me, &p).await?;
            }
        } else if st.transport != Transport::Stopped && self.beat.is_multiple_of(3) {
            // 讓出去之後，有人又播回我們的清單
            if let Some(id) = st.id {
                let known = !me.st().far.as_ref().is_none_or(|f| f.list.is_empty());
                if known && p.read(id).await.is_ok_and(|e| me.st().far.as_ref().is_some_and(|f| f.list.iter().any(|x| x.url == e.uri))) {
                    self.check(me, true).await?;
                    if let Some(f) = &mut me.st().far {
                        f.mine = f.list.iter().any(|x| x.guest.is_none());
                    }
                }
            }
        }
        Ok(())
    }

    /// 下一首的檔案換過（改了標籤），給過的網址就拿不到了：換成新的。換歌時看一次，之後偶爾再看。
    async fn renew_next(&mut self, me: &Arc<Player>) {
        let next = {
            let s = me.st();
            let Some(f) = &s.far else { return };
            f.place(s.on).and_then(|c| f.list[c + 1..].iter().find(|x| x.guest.is_none() && !x.doomed)).map(|x| (x.eid, x.id, x.url.clone()))
        };
        let Some((eid, id, url)) = next.filter(|n| self.ahead_of != Some(n.0) || self.beat.is_multiple_of(10)) else { return };
        let Some(song) = self.unless(me, self.src.song(id)).await else { return };
        self.ahead_of = Some(eid);
        if song.is_ok_and(|s| s.track.url != url) {
            if let Some(f) = &mut me.st().far {
                f.list.iter_mut().filter(|x| x.eid == eid).for_each(|x| x.doomed = true);
                f.dirty = true;
            }
        }
    }

    /// 佇列第 `i` 首的資料夾是不是連不到；是的話回到那首等它。
    async fn gone(&mut self, me: &Arc<Player>, i: i64, pos: f64, done: bool) -> bool {
        let Some(id) = me.at(i) else { return false };
        let Some(Err(Miss::Gone(why))) = self.song(me, id).await else { return false };
        if me.at(i) == Some(id) {
            self.back_to(me, i, pos, done, Some(why));
        }
        true
    }

    /// 回到佇列第 `i` 首的 `pos` 秒，自己接著播。使用者又按了別的就照他的。
    fn back_to(&self, me: &Player, i: i64, pos: f64, done: bool, why: Option<String>) {
        {
            let mut s = me.st();
            let s = &mut *s;
            let Some(f) = s.far.as_mut().filter(|f| matches!(f.act, None | Some(Act::Start { auto: true, .. }))) else { return };
            f.hush();
            f.act = Some(Act::Start { pos, at: Instant::now(), auto: true });
            (f.seen, f.details) = (None, None);
            s.enter(i, (pos, done), &mut After::default());
            (s.on, s.live, s.idle, s.finished, s.fails, s.skipped, s.error) = (None, true, false, false, 0, 0, why);
        }
        me.host.changed(true);
    }

    /// 把問到的狀態變成佇列的狀態。
    fn read(&mut self, me: &Player, s: &mut State, st: &Status, now: Instant, news: &mut News) -> Todo {
        let guess = s.guess(self.pace.rate);
        let Some(f) = &mut s.far else { return Todo::Nothing };
        if f.act.is_some() || !f.mine {
            self.gap &= f.mine;
            return Todo::Nothing;
        }
        if let Some(g) = &mut self.guard {
            let fits = g.fits(st, &self.pace);
            g.seen |= fits;
            let age = g.at.elapsed();
            // 過了一會兒卻在播別首，是真的換過去了；還停著的可能只是比較慢
            let still = matches!(g.want, Want::Play(..)) && st.transport != Transport::Stopped || self.cut.is_some();
            if !fits && (age < self.pace.lag || !g.seen && !still && age < self.pace.grace) {
                return self.slow(s, news);
            }
            if age >= self.pace.lag {
                self.guard = None;
            }
        }
        let on = st.transport != Transport::Stopped;
        if on {
            self.halted = None;
        }
        let Some(c) = f.place(s.on) else {
            self.gap = false;
            if s.live && !on {
                // 說在播卻不知道是哪一項，它又停著：不能一直說在播
                let (at, _) = *self.halted.get_or_insert((now, guess));
                return if at.elapsed() < self.pace.tick / 2 { Todo::Nothing } else { Todo::Why };
            }
            // 停著的時候有人在別處按了播放
            let Some(id) = st.id.filter(|_| on) else { return Todo::Nothing };
            let Some(k) = f.place(Some(id.into())) else { return Todo::Check };
            // 不知道是佇列第幾首時，找最近的同一首
            let near = || s.queue.iter().enumerate().filter(|x| *x.1 == f.list[k].id).map(|x| x.0 as i64).min_by_key(|x| (x - s.index).abs());
            let i = s.entry.get(&id.into()).copied().or_else(near);
            let Some(i) = i.filter(|_| f.list[k].guest.is_none()) else { return Todo::Nothing };
            let done = i == s.index && s.done();
            let from = if i == s.index { s.pos.min(st.seconds.into()) } else { 0.0 };
            if let Some(f) = &mut s.far {
                f.heard = (now, from);
            }
            s.entry.insert(id.into(), i);
            s.enter(i, (f64::from(st.seconds), done), &mut After::default());
            self.update(s, st, now, news);
            // 停著的時候清單沒有在補，換到的也可能不是停下的那首
            if let Some(f) = &mut s.far {
                f.dirty = true;
            }
            note(me, s, "resumed", 0.0);
            news.tell(true);
            return Todo::Nothing;
        };
        if !on {
            let (at, guess) = *self.halted.get_or_insert((now, guess));
            // 換歌的空檔也可能說停了，看兩次才算
            if at.elapsed() < self.pace.tick / 2 {
                return Todo::Nothing;
            }
            return self.stopped(me, s, st, c, guess, news);
        }
        let Some(id) = st.id else { return Todo::Nothing };
        let Some(k) = f.place(Some(id.into())) else { return if f.past.contains(&id) { Todo::Nothing } else { Todo::Check } };
        if k != c {
            let was = (s.index, f.seen.map_or(s.pos, |x| x.1));
            let (whole, mut missed, half) = if k > c { self.walk(s, c, k, guess, news) } else { (false, Vec::new(), None) };
            // 這中間它自己說開始過幾首：一首一首試過去的，還是直接換過去的（有人點了後面的、開了隨機）。沒有數的是 0
            let ran = self.tracks.saturating_sub(self.mark) as usize;
            // 人按下一首一秒最多三四下
            let fast = ran > 1 + (self.ago.as_secs_f64() * 4.0) as usize;
            // 走過的多半都開始過，又快到人按不出來，是一首一首試過去的；只開始過一兩首卻走了很遠，是有人點的
            let tried = fast && k > c && ran * 2 >= k - c;
            let jumped = missed.len() > 1 && (1..=missed.len()).contains(&ran) && !tried && self.src.asked() != Some(0);
            // 開始過不只一首，又沒有快到人按不出來：看不出來是按了幾下，還是檔案都拿不到（數字比編號早一點問到，會少一）。先當成按的，再去看檔案在不在
            let unsure = missed.first().copied().filter(|_| jumped && ran > 1 && half.is_none());
            if jumped {
                missed.clear();
            }
            // 沒有播到的那一首；都沒有跳過的話，是播到一半離開的
            let ask = match missed.first().copied().or(unsure) {
                Some(i) => Some((i, 0.0, false)),
                None => (k > c && !whole && s.index == was.0).then_some((was.0, was.1, s.counted)),
            };
            let f = s.far.as_mut().expect("上面看過");
            let guest = f.list[k].guest.is_some();
            let leap = k > c + 1 && (fast || missed.len() > 1 && ran > 0);
            // 斷線時跳過去的：照時間算應該播到一半的那首，其實沒有播到
            let ask = if leap { ask.or(half.map(|(i, done)| (i, 0.0, done))) } else { ask };
            if let Some((i, pos, done)) = ask.filter(|a| !guest && leap && unsure.is_none() && s.queue.get(a.0 as usize).copied() != self.retried) {
                // 一下子跳過好幾首：先停在第一首沒播到的，看看是為什麼
                s.enter(i, (pos, done), &mut After::default());
                s.on = None;
                news.tell(true);
                return Todo::Ask { i, pos, done, missed, leap: true };
            }
            if k < c {
                f.heard = (f.seen.map_or(now, |x| x.0), 0.0);
            }
            (f.at, f.details) = (Some(id), None);
            (self.began, self.waited, self.gap) = (false, None, false);
            self.skips = if (!whole || jumped) && !leap { self.skips + 1 } else { 0 };
            self.pressed = (self.skips > 0).then(Instant::now);
            if !guest {
                match s.entry.get(&id.into()).copied() {
                    Some(i) => {
                        // 中間放不進去的也算播不了
                        let away = if whole && !jumped && missed.is_empty() && s.repeat == "off" { (s.index + 1..i).filter_map(|j| Some((j, self.bad.get(s.queue.get(j as usize)?)?.why.clone()))).collect() } else { Vec::new() };
                        // 播完換過去的那一刻剛好有人插播、搬動，還沒輪到放進清單：接著播它們，不能跳過
                        let i = if whole && !jumped && missed.is_empty() && away.is_empty() && s.repeat != "one" && i > s.index + 1 { s.bring(i, s.index + 1); s.index + 1 } else { i };
                        s.enter(i, (0.0, false), &mut After::default());
                        s.on = Some(id.into());
                        self.update(s, st, now, news);
                        s.fails += missed.len() as u32;
                        if let Some((_, why)) = away.last() {
                            for (j, why) in &away {
                                s.fails += u32::from(!locked(why));
                                me.far.note(Event { at: crate::library::now(), kind: "failed", nth: *j, pos: 0.0, n: f64::from(s.fails) });
                            }
                            s.error = Some(why.clone());
                        } else if missed.is_empty() && (!whole || jumped) {
                            note(me, s, "moved", 0.0);
                        }
                        self.src.ahead([s.current(), s.following().and_then(|i| s.queue.get(i as usize).copied())].into_iter().flatten().collect());
                    }
                    None => {
                        // 改佇列時它剛好換過去了：馬上離開，改播佇列現在的下一首
                        s.on = Some(id.into());
                        next(s, me.far.rest());
                        // 沒有下一首了：它已經在播，要叫它停
                        if let Some(f) = s.far.as_mut().filter(|f| f.act.is_none()) {
                            f.act = Some(Act::Park);
                        }
                    }
                }
            } else {
                // 別人插進來的：佇列停在原地，等它播完
                (s.on, s.pos) = (Some(id.into()), if whole { s.dur } else { s.pos });
            }
            if let Some(f) = &mut s.far {
                f.dirty = true;
            }
            news.tell(true);
            let many = s.fails >= FAILS;
            return match ask.filter(|_| !guest) {
                Some((i, pos, done)) => Todo::Ask { i, pos, done, missed, leap: false },
                None if many => { s.check_end(); Todo::GiveUp }
                None => Todo::Nothing,
            };
        }
        self.gap = false;
        // 狀態分三次問：剛好在這中間停下來的，會拿到「在播、第 0 秒」。快播完時突然回到開頭，再看一次才算
        let end = f.list[c].dur;
        if st.seconds < 2 && end > 0.0 && guess + self.slack() >= end && !std::mem::replace(&mut self.doubt, true) {
            return Todo::Nothing;
        }
        self.doubt = false;
        if f.list[c].guest.is_some() {
            let paused = st.transport == Transport::Paused;
            f.seen = Some((now, st.seconds.into(), !paused));
            if f.pause.is_none() && s.paused != paused {
                s.paused = paused;
                news.tell(false);
            }
            return Todo::Nothing;
        }
        self.update(s, st, now, news);
        self.slow(s, news)
    }

    /// 同一首往前走。
    fn update(&mut self, s: &mut State, st: &Status, now: Instant, news: &mut News) {
        let Some(f) = &mut s.far else { return };
        let Some(id) = st.id else { return };
        let paused = st.transport == Transport::Paused;
        let dur = f.list.iter().find(|x| x.eid == id).map(|x| x.dur).filter(|d| *d > 0.0).unwrap_or(st.duration.into());
        if (s.on, s.idle, s.live, s.paused) != (Some(id.into()), false, true, paused) {
            news.tell(false);
        }
        (s.on, s.idle, s.live, s.finished, s.resume, s.hold) = (Some(id.into()), false, true, false, None, None);
        f.at = Some(id);
        f.loud = true;
        f.why = None;
        if f.pause.is_none() {
            s.paused = paused;
        }
        if f.seek.is_none() {
            s.pos = st.seconds.into();
            f.before = None;
            f.seen = Some((now, s.pos, !paused));
        }
        if s.dur != dur {
            s.dur = dur;
            news.tell(false);
        }
        self.began |= st.seconds > 0 || st.duration > 0;
        self.mark = st.tracks;
        self.reborn = false;
        if s.pos > s.base.0 {
            (s.fails, s.skipped) = (0, 0);
            self.waited = None;
            self.skips = 0;
            if self.retried == s.queue.get(s.index as usize).copied() {
                self.retried = None;
            }
            if s.error.take().is_some() {
                news.tell(false);
            }
        }
        news.count(s, false);
    }

    /// 等了很久還沒有聲音。
    fn slow(&mut self, s: &mut State, news: &mut News) -> Todo {
        let long = s.waiting() && self.waited.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(super::SLOW.into());
        if s.slow != long {
            s.slow = long;
            if long && self.src.asked() == Some(0) {
                s.error = Some(FIREWALL.into());
            }
            news.tell(false);
        }
        Todo::Nothing
    }

    /// 從第 `c` 項走到第 `k` 項：時間夠播完的算一次。回傳最後那首是不是播完的、哪幾首根本沒有播到、播到一半離開的是哪一首（算過沒有）。
    fn walk(&self, s: &mut State, c: usize, k: usize, guess: f64, news: &mut News) -> (bool, Vec<i64>, Option<(i64, bool)>) {
        let slack = self.slack();
        let (mut left, mut whole, mut missed, mut half) = (guess, true, Vec::new(), None);
        // 上次問到之後真的過了多久：後面那幾首加起來不能超過
        let mut real = s.far.as_ref().map_or(0.0, |f| f.seen.map_or(f.heard.0, |x| x.0).elapsed().as_secs_f64() * self.pace.rate);
        for j in c..k {
            let Some((guest, dur, eid)) = s.far.as_ref().map(|f| (f.list[j].guest.is_some(), f.list[j].dur, f.list[j].eid)) else { break };
            if guest {
                left = 0.0;
                continue;
            }
            if j > c {
                let Some(i) = s.entry.get(&eid.into()).copied() else { continue };
                s.enter(i, (0.0, false), &mut After::default());
                s.dur = dur;
                if let Some(f) = &mut s.far {
                    f.heard = (Instant::now(), real);
                }
            }
            let dur = if dur > 0.0 { dur } else { s.dur };
            let ended = dur > 0.0 && left + slack >= dur;
            if ended {
                news.count(s, true);
                left = (left - dur).max(0.0);
                real = real.min(left);
            } else if whole && left < slack && (j > c || !self.began && !self.pressed()) {
                missed.push(s.index);
            } else {
                s.pos = left;
                news.count(s, false);
                half = half.or(Some((s.index, s.counted)));
                (left, whole) = (0.0, false);
            }
        }
        if let Some(f) = &mut s.far {
            f.heard = (Instant::now(), real);
        }
        (whole, missed, half)
    }

    /// 現在這首是有人在播放機那邊剛換到的。一直換卻一首都沒有開始，就是真的播不了
    fn pressed(&self) -> bool {
        self.skips < 20 && self.src.asked() != Some(0) && self.pressed.is_some_and(|t| t.elapsed() < self.pace.grace)
    }

    /// 差這麼多秒以內算播完了：秒數沒有小數，問一次的間隔裡也會走。
    fn slack(&self) -> f64 {
        2.0 + self.pace.rate * self.pace.tick.as_secs_f64()
    }

    /// 它停了。在結尾就是播完一首，接下一首；在中間多半是有人按的，不要自己又播起來。
    fn stopped(&mut self, me: &Player, s: &mut State, st: &Status, c: usize, guess: f64, news: &mut News) -> Todo {
        let slack = self.slack();
        if !s.paused && self.cut.take().is_some_and(|t| t.elapsed() < self.pace.grace) {
            self.halted = None;
            // 是我們刪掉它正在播的才停的，不是有人按停：從使用者看到的地方接著播
            s.base = (s.pos, s.done());
            if let Some(f) = &mut s.far {
                f.act = Some(Act::Start { pos: s.pos, at: Instant::now(), auto: true });
            }
            note(me, s, "resume", 0.0);
            news.tell(true);
            return Todo::Nothing;
        }
        let Some(f) = &s.far else { return Todo::Nothing };
        let at = st.id.and_then(|id| f.place(Some(id.into()))).filter(|k| *k >= c);
        let guest = f.list[c].guest.is_some();
        let long = |k: usize, s: &State| s.far.as_ref().map(|f| f.list[k].dur).filter(|d| *d > 0.0).unwrap_or(s.dur);
        let full = |k: usize, t: f64, s: &State| { let d = long(k, s); d > 0.0 && t + slack >= d };
        // 停在結尾的，它說的秒數最準
        let end = st.id.is_some_and(|id| s.on == Some(id.into())) && st.seconds > 0 && full(c, st.seconds.into(), s);
        if guest || end || !self.reborn && full(c, guess, s) {
            let (mut done, mut left) = (c, (guess - long(c, s)).max(0.0));
            // 斷線期間可能播過好幾首才停
            if !self.gap {
                self.ahead = at == Some(c + 1);
            }
            let mut last = at.map(|k| k - usize::from(self.ahead && k > c));
            if self.gap && !self.reborn && last.is_none_or(|k| k <= c) {
                // 播完整份才停的不說停在哪裡：斷線期間它又開始過幾首，就往後算幾首
                last = Some((c + self.since as usize).min(s.far.as_ref().map_or(c, |f| f.list.len() - 1)));
            }
            while last.is_some_and(|k| k > done) && full(done + 1, left, s) {
                done += 1;
                left = (left - long(done, s)).max(0.0);
            }
            if done > c {
                self.walk(s, c, done, guess, news);
                let f = s.far.as_mut().expect("上面看過");
                let eid = f.list[done].eid;
                if let Some(i) = s.entry.get(&eid.into()).copied() {
                    s.enter(i, (0.0, false), &mut After::default());
                }
                s.on = Some(eid.into());
            }
            if !guest {
                news.count(s, true);
            }
            let late = self.gap && s.far.as_ref().and_then(|f| f.seen).is_some_and(|x| x.0.elapsed() >= self.pace.late);
            (self.halted, self.gap) = (None, false);
            let more = s.following().is_some() && s.fails < FAILS;
            next(s, me.far.rest());
            if more && (late || s.paused) {
                // 斷了太久，或剛按了暫停就播完：停在下一首，不要突然出聲
                s.park();
                if let Some(f) = &mut s.far {
                    f.hush();
                    f.why = late.then_some("reboot");
                }
            } else if more {
                note(me, s, "kick", 0.0);
            }
            news.tell(true);
            return Todo::Nothing;
        }
        if self.gap {
            // 斷線時停的：拿不到檔案，或整台重開
            (self.halted, self.gap) = (None, false);
            news.played.extend(self.pick_up(me, s));
            news.tell(true);
            return Todo::Nothing;
        }
        self.halted = None;
        if !self.began && !s.paused {
            if self.back.take().is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
                // 網路剛回來：斷線時拿不到檔案的那一首，再試一次才算播不了
                if let Some(f) = &mut s.far {
                    f.act = Some(Act::Start { pos: 0.0, at: Instant::now(), auto: true });
                }
                s.base = (0.0, s.done());
                note(me, s, "resume", 0.0);
                news.tell(true);
                return Todo::Nothing;
            }
            s.fails += 1;
            let i = s.index;
            next(s, me.far.rest());
            news.tell(true);
            return Todo::Ask { i, pos: 0.0, done: false, missed: vec![i], leap: false };
        }
        Todo::Why
    }

    /// 接回來了，歌卻停了：剛才還在播、沒有斷太久，就從停下的地方接著播。
    /// 斷線前就差一點播完的算播完，換下一首；回傳要算一次的歌。
    fn pick_up(&mut self, me: &Player, s: &mut State) -> Option<i64> {
        let f = s.far.as_mut()?;
        let (pos, fresh) = f.seen.map_or((s.pos, false), |x| (x.1, x.0.elapsed() < self.pace.late));
        s.pos = pos;
        if s.live && !s.paused && fresh {
            if s.dur > 0.0 && pos + self.slack() >= s.dur {
                let mut a = After::default();
                s.count_far(true, &mut a);
                note(me, s, "resume", 0.0);
                next(s, me.far.rest());
                return a.played;
            }
            s.base = (pos, s.done());
            let f = s.far.as_mut().expect("上面看過");
            f.act = Some(Act::Start { pos, at: Instant::now(), auto: true });
            note(me, s, "resume", 0.0);
        } else {
            s.park();
            if let Some(f) = &mut s.far {
                f.why = Some("reboot");
            }
        }
        None
    }

    // ---- 清單 ----

    /// 播放機的清單和記得的一不一樣。
    async fn compare(&mut self, me: &Arc<Player>, p: &lumin::Player) -> Said<()> {
        if self.edited.is_some_and(|t| t.elapsed() < self.pace.lag) || self.guard.is_some() {
            return Ok(());
        }
        let (_, ids) = match p.ids().await { Err(e) if !e.lost() => return Ok(()), r => r? };
        if me.st().far.as_ref().is_none_or(|f| f.list.iter().map(|x| x.eid).eq(ids)) {
            self.odd = 0;
            return Ok(());
        }
        self.odd += 1;
        if self.odd < 2 { Ok(()) } else { self.check(me, false).await }
    }

    /// 有動作逾時過：等它的清單更新了再認。
    async fn settle(&mut self, me: &Arc<Player>) -> Said<()> {
        if !self.unsure {
            return Ok(());
        }
        let rest = self.edited.map_or(Duration::ZERO, |t| self.pace.lag.saturating_sub(t.elapsed()));
        sleep(rest).await;
        self.check(me, false).await
    }

    /// 重新認播放機的清單。`gap`：斷過線、換過來源，編號可能都不同了，用網址認。
    async fn check(&mut self, me: &Arc<Player>, mut gap: bool) -> Said<()> {
        let Some(p) = self.p.clone() else { return Ok(()) };
        if gap && me.st().far.as_ref().is_none_or(|f| f.list.is_empty()) {
            self.gap = false;
            (self.unsure, self.tried) = (false, None);
            return Ok(());
        }
        let (_, ids) = p.ids().await?;
        if ids.is_empty() && !gap {
            // 開始過幾首的數字變少了：是重開得很快、沒有發現斷線，不是別人清掉的
            match p.time().await {
                Err(e) if e.lost() => return Err(e),
                Ok(t) if t.tracks < self.tracks => (gap, self.gap, self.reborn, self.tracks) = (true, true, true, t.tracks),
                _ => {}
            }
        }
        let mut got = HashMap::new();
        for part in ids.chunks(100) {
            match p.read_list(part).await {
                Ok(l) => got.extend(l.into_iter().map(|e| (e.id, e))),
                Err(e) if e.lost() => return Err(e),
                Err(_) => {}
            }
        }
        // 認得的編號卻是別首：整份重新編過了（播放機裡面的程式重開），編號都不能信
        gap |= me.st().far.as_ref().is_some_and(|f| f.list.iter().any(|x| x.guest.is_none() && got.get(&x.eid).is_some_and(|e: &lumin::Entry| e.uri != x.url)));
        // 認得的編號一個都不在，歌卻還是我們的：也是整份重新編過，不是被換掉
        gap |= me.st().far.as_ref().is_some_and(|f| {
            let own: Vec<&Item> = f.list.iter().filter(|x| x.guest.is_none()).collect();
            own.iter().all(|x| !got.contains_key(&x.eid)) && own.iter().any(|x| got.values().any(|e| e.uri == x.url))
        });
        let (played, told) = self.sort_out(me, ids, got, gap);
        if let Some(id) = played {
            me.host.played(id);
        }
        if told {
            me.host.changed(true);
        }
        Ok(())
    }

    /// 把播放機現在的清單和記得的對起來。回傳要算一次的歌、佇列有沒有變。
    fn sort_out(&mut self, me: &Player, ids: Vec<u32>, mut got: HashMap<u32, lumin::Entry>, gap: bool) -> (Option<i64>, bool) {
        (self.odd, self.unsure) = (0, false);
        let mut tried = self.tried.take();
        let mut s = me.st();
        let s = &mut *s;
        let (index, live) = (s.index, s.live);
        let Some(f) = &mut s.far else { return (None, false) };
        // 使用者剛按了播放、還沒輪到：照他的，不要因為清單變了就停下來
        let asked = matches!(f.act, Some(Act::Start { auto: false, .. })) || self.starting == Some(false);
        // 暫停著斷線、重開，這時按了繼續也是要播
        let waiting = matches!(f.act, Some(Act::Start { .. })) || self.starting.is_some() || f.pause == Some(false);
        let was = f.place(s.on);
        let mut old: Vec<Option<Item>> = std::mem::take(&mut f.list).into_iter().map(Some).collect();
        let known: HashMap<String, Item> = old.iter().flatten().filter(|x| x.guest.is_none()).map(|x| (x.url.clone(), x.clone())).collect();
        let (mut list, mut entry, mut on, mut at, mut fresh) = (Vec::new(), HashMap::new(), None, None, Vec::new());
        for id in ids {
            let hit = match got.get(&id).filter(|_| gap) {
                Some(e) => old.iter().position(|x| x.as_ref().is_some_and(|x| x.url == e.uri)),
                None => old.iter().position(|x| x.as_ref().is_some_and(|x| x.eid == id)),
            };
            if let Some(mut x) = hit.and_then(|k| old[k].take()) {
                if let Some(i) = s.entry.get(&x.eid.into()) {
                    entry.insert(i64::from(id), *i);
                }
                on = on.or((s.on == Some(x.eid.into())).then_some(i64::from(id)));
                at = at.or((f.at == Some(x.eid)).then_some(id));
                x.eid = id;
                list.push(x);
                continue;
            }
            let e = got.remove(&id).unwrap_or_default();
            if let Some(mut x) = tried.take_if(|x| x.url == e.uri) {
                // 逾時的那次其實放進去了
                x.eid = id;
                list.push(x);
                continue;
            }
            if !gap && f.past.contains(&id) {
                // 我們刪掉的，它說的清單還沒跟上：不是別人加的
                list.push(Item { eid: id, id: 0, url: e.uri, dur: 0.0, sent: Value::Null, guest: None, doomed: true });
                continue;
            }
            fresh.push(list.len());
            let t = lumin::Track::read(&e.metadata).unwrap_or_default();
            let ours = known.get(&e.uri).filter(|_| !gap);
            list.push(match ours {
                // 換了位置的，原本那一項會不見；沒有不見就是多出來的一份，拿掉
                Some(x) => Item { eid: id, doomed: !old.iter().flatten().any(|o| o.id == x.id), ..x.clone() },
                None => Item { eid: id, id: 0, url: e.uri, dur: t.seconds.unwrap_or(0.0), sent: Value::Null, guest: Some(guest(&t)), doomed: false },
            });
        }
        // 編號 0 是我們刪掉、它還沒跟上的
        let own = list.iter().filter(|x| x.guest.is_none() && x.id != 0).count();
        let empty = list.is_empty();
        // 現在這首之後少掉的
        let missing: Vec<Item> = old.into_iter().enumerate().filter(|(k, _)| was.is_none_or(|w| *k > w)).filter_map(|(_, x)| x).filter(|x| x.guest.is_none() && !x.doomed).collect();
        (f.list, f.at) = (list, at);
        if own == 0 {
            f.list.clear();
            s.entry.clear();
            if empty && gap {
                // 重開過，什麼都沒了
                self.gap = false;
                note(me, s, "reboot", 0.0);
                let played = if live && !waiting { self.pick_up(me, s) } else { None };
                s.on = None;
                return (played, true);
            }
            f.mine = false;
            (self.gap, s.on) = (false, None);
            if live && !asked {
                note(me, s, "taken", 0.0);
                s.park();
                if let Some(f) = &mut s.far {
                    f.hush();
                    f.why = Some("taken");
                }
            }
            return (None, live);
        }
        if gap {
            (s.entry, s.on) = (entry, on);
            f.dirty = true;
            if self.reborn && on.is_none() && live && !waiting {
                // 重開的那一刻剛好補了後面的歌進去，清單裡只有它們：正在播的那首沒了，不是有人按停
                self.gap = false;
                note(me, s, "reboot", 0.0);
                return (self.pick_up(me, s), true);
            }
            return (None, false);
        }
        if missing.len() > 5.max(own / 3) {
            // 一口氣少了一大半，不是在挑歌：讓給他
            f.mine = false;
            note(me, s, "taken", missing.len() as f64);
            if live && !asked {
                s.park();
                if let Some(f) = &mut s.far {
                    f.hush();
                    f.why = Some("taken");
                }
            }
            return (None, true);
        }
        // 別人刪的、換位置的，佇列跟上；不然會一直搶
        let mut gone = 0;
        for x in &missing {
            if let Some(i) = s.entry.remove(&x.eid.into()).filter(|i| *i > index || *i < index && s.repeat == "all") {
                if s.queue.get(i as usize) == Some(&x.id) {
                    s.cut_out(i);
                    gone += 1;
                }
            }
        }
        let mut added = 0;
        for k in fresh {
            let Some(f) = &s.far else { break };
            let (eid, id, guest) = (f.list[k].eid, f.list[k].id, f.list[k].guest.is_some());
            if f.list[k].doomed {
                continue;
            }
            added += 1;
            if guest {
                continue;
            }
            let before = f.list[..k].iter().rev().find_map(|x| s.entry.get(&x.eid.into())).copied().unwrap_or(s.index);
            let to = (before + 1).clamp(0, s.len());
            s.shift(to, 1);
            s.index += i64::from(to <= s.index);
            s.queue.insert(to as usize, id);
            s.entry.insert(eid.into(), to);
        }
        if gone > 0 {
            note(me, s, "removed", f64::from(gone));
        }
        if added > 0 {
            note(me, s, "added", f64::from(added));
        }
        s.outdated.clear();
        if let Some(f) = &mut s.far {
            f.dirty = true;
        }
        (None, gone + added > 0)
    }

    /// 第一次連上，它正在播的剛好是我們之前放的（Rondo 當掉過）：認回來，不必重新開始。
    async fn adopt(&mut self, me: &Arc<Player>) -> Said<()> {
        let Some(p) = self.p.clone() else { return Ok(()) };
        let st = p.status().await?;
        let Some(id) = st.id.filter(|_| st.transport != Transport::Stopped && !self.urgent(me)) else { return Ok(()) };
        let first = match p.read(id).await { Err(e) if e.lost() => return Err(e), r => r.ok().and_then(|e| self.src.whose(&e.uri)) };
        let Some(first) = first else { return Ok(()) };
        let (_, ids) = p.ids().await?;
        let mut all = Vec::new();
        for part in ids.chunks(100) {
            all.extend(p.read_list(part).await?);
        }
        let heard = me.host.heard(first).is_some_and(|ago| ago * self.pace.rate < f64::from(st.seconds) + 3.0);
        let played = {
            let mut s = me.st();
            let s = &mut *s;
            if s.live || s.far.as_ref().is_none_or(|f| f.act.is_some()) {
                return Ok(());
            }
            let near = s.queue.iter().enumerate().filter(|x| *x.1 == first).map(|x| x.0 as i64).min_by_key(|i| (i - s.index).abs());
            let Some(mut i) = near else { return Ok(()) };
            // 當掉之前可能已經算過這一次了
            let done = i == s.index && s.done() || heard;
            let mut news = News::default();
            let (mut list, mut entry, mut past) = (Vec::new(), HashMap::new(), false);
            for e in all {
                let song = self.src.whose(&e.uri);
                let t = lumin::Track::read(&e.metadata).unwrap_or_default();
                if past {
                    // 清單後面的照順序對到佇列後面的
                    if let Some(j) = song.and_then(|x| (i + 1..s.len()).find(|j| s.queue[*j as usize] == x)) {
                        i = j;
                        entry.insert(i64::from(e.id), j);
                    }
                } else if e.id == id {
                    past = true;
                    entry.insert(i64::from(id), i);
                }
                let guest = song.is_none().then(|| guest(&t));
                list.push(Item { eid: e.id, id: song.unwrap_or(0), url: e.uri, dur: t.seconds.unwrap_or(0.0), sent: Value::Null, guest, doomed: false });
            }
            let Some(i) = entry.get(&i64::from(id)).copied() else { return Ok(()) };
            s.entry = entry;
            let from = if i == s.index { s.left(i).0 } else { 0.0 };
            s.enter(i, (0.0, done), &mut After::default());
            s.on = Some(id.into());
            if let Some(f) = &mut s.far {
                (f.list, f.mine, f.dirty, f.heard) = (list, true, true, (Instant::now(), from));
            }
            self.update(s, &st, Instant::now(), &mut news);
            news.played
        };
        // 已經過半的現在就算一次，之後不會再算
        for id in played {
            me.host.played(id);
        }
        me.host.changed(true);
        Ok(())
    }

    async fn drop(&mut self, me: &Player, p: &lumin::Player, eid: u32) -> Said<()> {
        if let Some(x) = me.st().far.as_mut().and_then(|f| f.list.iter_mut().find(|x| x.eid == eid)) {
            x.doomed = true;
        }
        let r = p.delete(eid).await;
        self.edited = Some(Instant::now());
        if let Err(e) = r {
            if e.lost() {
                self.unsure = true;
                return Err(e);
            }
        }
        let mut s = me.st();
        s.entry.remove(&eid.into());
        if let Some(f) = &mut s.far {
            f.forget(eid);
        }
        Ok(())
    }

    /// 停著的時候：佇列裡已經沒有的先拿掉，別人從播放機按播放才不會播到它。其他的等播了再補。
    async fn trim(&mut self, me: &Arc<Player>, p: &lumin::Player) -> Said<bool> {
        self.settle(me).await?;
        let gone: Vec<u32> = {
            let s = me.st();
            // 待機中不去動它，免得叫醒
            let Some(f) = s.far.as_ref().filter(|f| f.mine && f.why != Some("standby")) else { return Ok(false) };
            let all: HashSet<i64> = s.queue.iter().copied().collect();
            f.list.iter().filter(|x| x.guest.is_none() && !all.contains(&x.id)).map(|x| x.eid).collect()
        };
        for eid in gone {
            if self.urgent(me) || me.st().live {
                return Ok(true);
            }
            self.drop(me, p, eid).await?;
        }
        Ok(false)
    }

    /// 補清單，一次一首；使用者要別的、該看狀態了就先停。回傳還有沒有沒做完的。
    async fn sync(&mut self, me: &Arc<Player>) -> Said<bool> {
        let Some(p) = self.p.clone() else { return Ok(false) };
        // 問一次狀態就超過一秒的播放機，每次至少也要補一首，不然清單永遠補不滿
        let mut first = true;
        loop {
            if !me.st().far.as_ref().is_some_and(|f| f.mine && f.dirty) {
                return Ok(false);
            }
            if !me.st().live {
                return self.trim(me, &p).await;
            }
            let fresh = std::mem::take(&mut first);
            if self.urgent(me) || !fresh && self.last.is_some_and(|t| t.elapsed() >= self.pace.tick) {
                return Ok(true);
            }
            self.settle(me).await?;
            let guests = me.st().far.as_ref().map_or(0, |f| f.list.iter().filter(|x| x.guest.is_some()).count());
            let most = AHEAD.min((self.max.max(2) as usize - 1).saturating_sub(1 + guests).max(1));
            let step = me.step(most, &self.bad, self.base.as_deref());
            // 要動它的清單了：別人可能剛清掉、改過，還沒輪到比對。照舊的改會把歌塞進別人的清單
            if fresh && step != Step::Done || matches!(step, Step::Drop(eid) if me.next_up() == Some(eid)) {
                // 它剛換到下一首：先看過再改，不然會刪到正在播的，或把插播的放到後面去
                if self.passed(me, &p).await? {
                    let now = self.last.is_some_and(|t| t.elapsed() > self.pace.tick / 5);
                    if now {
                        self.last = None;
                    }
                    return Ok(now);
                }
            }
            if fresh && step != Step::Done && self.edited.is_none_or(|t| t.elapsed() >= self.pace.lag) {
                let ids = match p.ids().await { Err(e) if e.lost() => return Err(e), r => r.ok() };
                if ids.is_some_and(|(_, ids)| me.st().far.as_ref().is_some_and(|f| !f.list.iter().map(|x| x.eid).eq(ids))) {
                    self.check(me, false).await?;
                    continue;
                }
                if self.urgent(me) {
                    return Ok(true);
                }
            }
            match step {
                Step::Done => return Ok(false),
                Step::Drop(eid) => {
                    if me.next_up() == Some(eid) && self.edge.is_some_and(|t| t.elapsed() < self.pace.lag) {
                        self.cut = Some(Instant::now());
                    }
                    self.drop(me, &p, eid).await?;
                }
                Step::Add { after, i, id } => {
                    if self.add(me, &p, after, i, id).await?.is_none() {
                        return Ok(self.urgent(me));
                    }
                }
            }
        }
    }
}

fn note(me: &Player, s: &State, kind: &'static str, n: f64) {
    me.far.note(Event { at: crate::library::now(), kind, nth: s.index, pos: round2(s.pos), n: round2(n) });
}

/// 這首結束了：換下一首，由背景的工作叫它播；沒有了就是播完。`rest`：睡眠定時播完停下來的，叫它待機。
fn next(s: &mut State, rest: bool) {
    let slept = matches!(s.sleep, Some(Sleep::Track | Sleep::Album));
    let to = s.following();
    s.check_end();
    let Some(f) = &mut s.far else { return };
    (f.seen, f.details) = (None, None);
    if !s.live {
        s.on = None;
        f.act = (slept && rest).then_some(Act::Rest);
        return;
    }
    let Some(i) = to else { return };
    f.act = Some(Act::Start { pos: 0.0, at: Instant::now(), auto: true });
    let fails = s.fails;
    s.enter(i, (0.0, false), &mut After::default());
    (s.on, s.idle, s.fails) = (None, false, fails);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每次都換編號、名字很長的裝置：清單不會一直變長，正在回應的不會被擠掉。
    #[test]
    fn strangers_do_not_pile_up() {
        let d = Desk::default();
        let at = lumin::http::Url::parse("http://192.168.1.9/d.xml").unwrap();
        let ip = IpAddr::from([192, 168, 1, 9]);
        let one = |id: String| Device { location: at.clone(), ip, local: ip, udn: id, name: "U2".into(), maker: String::new(), model: String::new(), model_number: String::new(), services: vec![] };
        for i in 0..500 {
            lock(&d.seen).iter_mut().for_each(|s| s.on = s.id == "lumin/真的");
            d.found(&one(format!("假的{i}")));
            if i == 0 {
                d.found(&one("真的".into()));
            }
        }
        let l = lock(&d.seen);
        assert!(l.len() <= KNOWN && l.iter().any(|s| s.id == "lumin/真的"), "{}", l.len());
        let g = guest(&lumin::Track { title: "長".repeat(1 << 20), artists: vec!["人".repeat(1 << 20)], ..Default::default() });
        assert_eq!((g.0.chars().count(), g.1.chars().count()), (300, 300));
    }
}
