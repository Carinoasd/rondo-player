//! 手機遙控：另開一個連接埠給區網與 Tailscale，和本機介面完全分開。
//!
//! 沒有配對的手機只拿得到配對畫面；配對過的也只能用下面 `router` 列出的功能。
use crate::db::lock;
use crate::library::now;
use crate::server::{self as srv, App};
use axum::body::Bytes;
use axum::extract::connect_info::Connected;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::IncomingStream;
use axum::Router;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

type Result<T> = std::result::Result<T, String>;

pub const PORT: u16 = 7475;
/// 配對碼的有效時間，與每個裝置可以打錯的次數
const LIFE: Duration = Duration::from_secs(120);
const TRIES: u32 = 5;
const PHONES: usize = 20;
/// 同時的連線：配對過的全部、同一個位址
const LINKS: (usize, usize) = (256, 32);
/// 還沒說自己是誰的連線，和配對過的分開算。滿了就切掉占最多的那個位址最早的一條，不是不收新的：
/// 配對過的手機每條新連線一開始也在這裡，送出第一個要求才認得出來
const STRANGERS: usize = 64;
/// 沒有往來多久就中斷；即時更新的連線每 25 秒有一次往來
const QUIET: Duration = Duration::from_secs(75);
/// 送音檔時，手機緩衝滿了或暫停就不收，等久一點才切斷
const PAUSED: Duration = Duration::from_secs(1800);
/// 內容要在這個時間內送完
const SEND: Duration = Duration::from_secs(10);
const CONTROL: &str = "control";
/// 在手機播放、下載到手機：配對時沒有，只能從電腦開
pub const PLAY: &str = "play";
pub const DOWNLOAD: &str = "download";
/// 整理播放清單與貼標籤，見 `playlist_api::phone`；一樣只能從電腦開
pub const LISTS: &str = "lists";
/// 只顯示正在播的螢幕，能用的只有 `shows`。存的時候拿掉 `control`：退回舊版時它等於沒有配對，不會變成能遙控。
const SCREEN: &str = "screen";
/// 點歌的客人：能搜尋、看接下來放什麼、把歌加到最後面，見 `asks`。不存進資料庫，收回或關掉 Rondo 就沒有了。
const GUEST: &str = "guest";
/// 同時幾個客人、一個人最多幾首還沒播
const GUESTS: usize = 50;
const WAITING: usize = 5;
/// 點歌的 QR code 用多久
const PARTY: Duration = Duration::from_secs(12 * 3600);
/// 設定了 `tailscale serve` 時，全部手機都從本機這個位址連進來
const SERVED: usize = 200;
const LETTERS: &[u8; 31] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";

#[derive(Clone)]
struct Phone {
    id: i64,
    name: String,
    /// 權杖只留雜湊值，資料庫外流也不能拿來登入
    hash: String,
    added: f64,
    seen: f64,
    /// 可以做什麼。配對時只有遙控（或只顯示正在播），其他的要在電腦上開
    can: Vec<String>,
}

impl Phone {
    fn may(&self, what: &str) -> bool {
        let has = |x: &str| self.can.iter().any(|c| c == x);
        // 螢幕以前有的權限留著，改回手機時還在，但現在都不算
        has(what) && (what == SCREEN || !has(SCREEN)) && (what == GUEST || !has(GUEST))
    }
}

struct Code {
    text: String,
    until: Instant,
    /// 每個位址試過幾次；分開算，別的裝置亂猜才不會讓手機配不成
    tries: HashMap<IpAddr, u32>,
}

#[derive(Default)]
struct Inner {
    on: bool,
    /// 正在聽的連接埠；0 表示沒有在聽
    port: u16,
    error: Option<String>,
    phones: Vec<Phone>,
    code: Option<Code>,
    /// 這組配對碼是給螢幕用的
    screen: bool,
    /// 正在開放點歌。和配對碼不同，一組可以給很多人用
    party: Option<Code>,
    /// 每個客人點過的歌
    asked: HashMap<i64, Vec<i64>>,
    stop: Option<watch::Sender<bool>>,
    /// `tailscale serve` 的完整主機名；只收這一個
    host: Option<String>,
    /// 自己選的連接埠；沒有選就用預設的
    chosen: Option<u16>,
    /// 上次有已配對的手機經過 HTTPS 連進來的時間
    through: Option<f64>,
}

/// 一條連線目前是哪支手機在用（0 是沒有配對的），以及立刻切斷它的開關。
struct Wire {
    phone: AtomicI64,
    cut: watch::Sender<bool>,
    /// 正在送音檔
    stream: AtomicBool,
}

pub struct Remote {
    s: Mutex<Inner>,
    /// 開關與撤銷時通知，已經連上的手機立刻重新檢查
    changed: watch::Sender<u64>,
    first: u16,
    ops: tokio::sync::Mutex<()>,
    /// 有沒存成的變更，正在背景重試
    unsaved: AtomicBool,
    /// 開著的連線與它的位址，先來的在前
    wires: Mutex<Vec<(IpAddr, Weak<Wire>)>>,
    /// 最近播的兩首；螢幕只能問這兩首
    shown: Mutex<[i64; 2]>,
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(|e| format!("無法產生亂數：{e}"))?;
    Ok(b)
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |x, (a, b)| x | (a ^ b)) == 0
}

pub(crate) fn new_code() -> Result<String> {
    let mut out = String::new();
    while out.len() < 8 {
        // 超出整數倍的部分重抽，每個字的機會才一樣
        out.extend(random::<16>()?.into_iter().filter(|b| *b < 248).map(|b| LETTERS[b as usize % 31] as char).take(8 - out.len()));
    }
    Ok(out)
}

/// 只接受家用網路、Tailscale 與本機；路由器誤開對外也連不進來。
fn local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local() || tailscale(ip),
        IpAddr::V6(_) => false,
    }
}

fn tailscale(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..128).contains(&o[1])
}

/// Tailscale 自己的位址，包含 IPv6 的 fd7a:115c:a1e0::/48。
fn tailnet(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => tailscale(ip),
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// `tailscale serve` 的主機名：小寫、完整、只能是 ts.net 底下的，可以帶連接埠。
fn host_name(text: &str) -> Option<String> {
    let t = text.trim().to_ascii_lowercase();
    let t = t.strip_prefix("https://").unwrap_or(&t);
    let t = t.strip_suffix('/').unwrap_or(t);
    let (name, port) = t.split_once(':').map_or((t, None), |(n, p)| (n, Some(p)));
    let label = |l: &str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    let port = match port {
        None | Some("443") => String::new(),
        Some(p) => format!(":{}", p.parse::<u16>().ok().filter(|n| *n > 0 && n.to_string() == p)?),
    };
    (name.len() <= 253 && name.ends_with(".ts.net") && name.split('.').count() >= 4 && name.split('.').all(label)).then(|| format!("{name}{port}"))
}

/// 經過 `tailscale serve` 進來的要求，實際是哪個位址。
///
/// 三件事都要成立：連線兩端都是本機、Host 就是使用者設定的那一個、對方是自己 tailnet 裡的裝置。
/// 別的網站就算把網域指到 127.0.0.1，Host 也會是它自己的名稱；對外公開的 Funnel 另外有標記，一律不收。
fn served(host: Option<&str>, ends: Ends, h: &HeaderMap) -> Option<IpAddr> {
    let host = host?;
    let inside = |a: SocketAddr| a.ip().to_canonical().is_loopback();
    if !inside(ends.peer) || !ends.here.is_some_and(inside) || !srv::one(h, header::HOST)?.eq_ignore_ascii_case(host) || h.contains_key("tailscale-funnel-request") {
        return None;
    }
    if srv::one(h, header::ORIGIN).is_some_and(|o| o.strip_prefix("https://") != Some(host)) {
        return None;
    }
    let from: IpAddr = srv::one(h, header::HeaderName::from_static("x-forwarded-for"))?.trim().parse().ok()?;
    tailnet(from).then_some(from)
}

/// 手機可以連的位址，最可能用到的排前面。
fn addresses() -> Vec<Ipv4Addr> {
    // 只是問系統會從哪個介面出去，不會送出任何封包
    let main = UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9").and_then(|()| s.local_addr())).ok().map(|a| a.ip());
    let mut all: Vec<Ipv4Addr> = if_addrs::get_if_addrs().unwrap_or_default().into_iter().filter_map(|i| match i.ip() {
        IpAddr::V4(ip) if local(ip.into()) && !ip.is_loopback() && !ip.is_link_local() => Some(ip),
        _ => None,
    }).collect();
    all.sort_by_key(|ip| (Some(IpAddr::V4(*ip)) != main, tailscale(*ip), *ip));
    all.dedup();
    all
}

/// QR code 的黑格，組成一條 SVG 路徑。
pub(crate) fn qr(text: &str) -> Value {
    let Ok(q) = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium) else { return Value::Null };
    let n = q.size();
    let d: String = (0..n).flat_map(|y| (0..n).map(move |x| (x, y))).filter(|(x, y)| q.get_module(*x, *y)).map(|(x, y)| format!("M{x} {y}h1v1h-1z")).collect();
    json!({"size": n, "d": d})
}

/// 從瀏覽器的自我介紹取一個認得出來的名稱。
fn phone_name(agent: &str) -> String {
    let kind = ["iPhone", "iPad"].into_iter().find(|k| agent.contains(k));
    let model = agent.split_once("Android ").and_then(|(_, r)| r.split(')').next()?.split(';').nth(1)).map(str::trim).filter(|m| m.len() > 1);
    let name = kind.or(model).unwrap_or(if agent.contains("Android") { "Android" } else { desk(agent).unwrap_or("瀏覽器") });
    name.chars().filter(|c| !c.is_control()).take(40).collect()
}

/// 別台電腦；同一台可能用兩種瀏覽器配對，所以分開寫。
fn desk(agent: &str) -> Option<&'static str> {
    let (mac, chrome) = (agent.contains("Macintosh"), agent.contains("Chrome/"));
    Some(match (mac, chrome, agent.contains("Safari/")) {
        (true, true, _) => "Mac Chrome",
        (true, false, true) => "Mac Safari",
        (true, ..) => "Mac",
        _ if agent.contains("Windows NT") => "Windows",
        _ => return None,
    })
}

/// 可以自己選的連接埠；1024 以下的留給系統。
fn choice(n: u64) -> Option<u16> {
    u16::try_from(n).ok().filter(|n| *n >= 1024)
}

/// 開不起來的原因，寫成看得懂的話。
fn refused(e: &std::io::Error, port: u16) -> String {
    match e.kind() {
        std::io::ErrorKind::AddrInUse => format!("連接埠 {port} 已被使用"),
        std::io::ErrorKind::PermissionDenied => format!("系統不允許使用連接埠 {port}"),
        _ => e.to_string(),
    }
}

impl Remote {
    pub fn new(saved: Option<Value>, first: u16) -> Self {
        let v = saved.unwrap_or_default();
        let text = |p: &Value, k: &str| p[k].as_str().map(str::to_string);
        let phones = v["phones"].as_array().into_iter().flatten().filter_map(|p| {
            Some(Phone { id: p["id"].as_i64()?, name: text(p, "name")?, hash: text(p, "hash").filter(|h| h.len() == 64)?, added: p["added"].as_f64()?, seen: p["seen"].as_f64()?,
                can: p["can"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_string)).collect() })
        }).collect();
        Self { s: Mutex::new(Inner { on: v["on"] == true, phones, host: v["host"].as_str().and_then(host_name), chosen: v["port"].as_u64().and_then(choice), ..Inner::default() }), changed: watch::channel(0).0, first, ops: Default::default(), unsaved: AtomicBool::new(false), wires: Mutex::default(), shown: Mutex::default() }
    }

    pub fn on(&self) -> bool {
        lock(&self.s).on
    }

    fn saved(&self) -> Value {
        let s = lock(&self.s);
        json!({"on": s.on, "host": s.host, "port": s.chosen, "phones": s.phones.iter().filter(|p| !p.may(GUEST)).map(|p| json!({"id": p.id, "name": p.name, "hash": p.hash, "added": p.added, "seen": p.seen, "can": p.can})).collect::<Vec<_>>()})
    }

    fn view(&self) -> Value {
        let s = lock(&self.s);
        json!({"on": s.on, "port": s.port, "wanted": s.chosen.unwrap_or(self.first), "error": s.error, "host": s.host, "addresses": if s.on { addresses() } else { vec![] },
               "party": s.party.is_some(), "guests": s.phones.iter().filter(|p| p.may(GUEST)).count(),
               "phones": s.phones.iter().filter(|p| !p.may(GUEST)).map(|p| json!({"id": p.id, "name": p.name, "added": p.added, "seen": p.seen, "play": p.may(PLAY), "download": p.may(DOWNLOAD), "lists": p.may(LISTS), "screen": p.may(SCREEN)})).collect::<Vec<_>>()})
    }

    /// 檢查外出連線要用的：正在聽的連接埠、從哪個開始試、主機名、上次連進來的時間。
    pub(crate) fn facts(&self) -> (u16, u16, Option<String>, Option<f64>) {
        let s = lock(&self.s);
        (s.port, s.chosen.unwrap_or(self.first), s.host.clone(), s.through)
    }

    /// 換掉 `tailscale serve` 的主機名；空的就是不收。
    pub(crate) async fn host(&self, app: &Arc<App>, host: Option<String>) -> Result<()> {
        let old = std::mem::replace(&mut lock(&self.s).host, host.clone());
        // 換掉之後，用舊名稱連著的也要中斷
        if old.is_some() && old != host {
            self.cut(None);
        }
        save(app).await
    }

    /// 手機的編號與名稱。
    pub fn phones(&self) -> Vec<(i64, String)> {
        lock(&self.s).phones.iter().map(|p| (p.id, p.name.clone())).collect()
    }

    pub fn can(&self, id: i64, what: &str) -> bool {
        let s = lock(&self.s);
        s.on && s.phones.iter().any(|p| p.id == id && p.may(what))
    }

    /// 送出過正在播這一首。
    pub(crate) fn showed(&self, id: i64) {
        let mut s = lock(&self.shown);
        if s[0] != id {
            *s = [id, s[0]];
        }
    }

    /// 還能不能再收一條連線。沒配對的滿了就讓出一條。
    fn room(&self) -> bool {
        let mut all = lock(&self.wires);
        all.retain(|(_, w)| w.strong_count() > 0);
        let live: Vec<(IpAddr, Arc<Wire>)> = all.iter().filter_map(|(ip, w)| Some((*ip, w.upgrade()?))).filter(|(_, w)| !*w.cut.borrow()).collect();
        let (new, known): (Vec<_>, Vec<_>) = live.into_iter().partition(|(_, w)| w.phone.load(Ordering::SeqCst) == 0);
        if known.len() >= LINKS.0 {
            return false;
        }
        if new.len() >= STRANGERS {
            let mut n: HashMap<IpAddr, usize> = HashMap::new();
            new.iter().for_each(|(ip, _)| *n.entry(*ip).or_default() += 1);
            let most = n.values().max().copied().unwrap_or(0);
            if let Some((_, w)) = new.iter().find(|(ip, _)| n[ip] == most) {
                w.cut.send_replace(true);
            }
        }
        true
    }

    /// 切斷這支手機的所有連線，送到一半的也一樣。
    fn cut(&self, phone: Option<i64>) {
        lock(&self.wires).retain(|(_, w)| w.upgrade().inspect(|w| if phone.is_none_or(|p| p == w.phone.load(Ordering::SeqCst)) { w.cut.send_replace(true); }).is_some());
    }

    /// 網頁用 Cookie；以後的 App 用 `Authorization: Bearer`。
    fn token(headers: &HeaderMap) -> Option<&str> {
        if let Some(t) = headers.get(header::AUTHORIZATION) {
            return t.to_str().ok()?.strip_prefix("Bearer ");
        }
        headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|c| c.trim().strip_prefix("rondo="))
    }

    /// 權杖對應的手機；關閉或撤銷之後就沒有了。
    fn who(&self, headers: &HeaderMap) -> Option<i64> {
        let h = hash(Self::token(headers).filter(|t| t.len() == 64)?);
        let mut s = lock(&self.s);
        if !s.on {
            return None;
        }
        let p = s.phones.iter_mut().find(|p| same(&p.hash, &h) && (p.may(CONTROL) || p.may(SCREEN) || p.may(GUEST)))?;
        p.seen = now();
        Some(p.id)
    }

    pub fn valid(&self, id: i64) -> bool {
        let s = lock(&self.s);
        s.on && s.phones.iter().any(|p| p.id == id)
    }

    pub fn watch(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// 用掉配對碼。過期就作廢；同一個裝置打錯太多次，這組碼對它就作廢。
    fn redeem(&self, ip: IpAddr, text: &str) -> bool {
        let mut s = lock(&self.s);
        let on = s.on;
        let Some(c) = s.code.as_mut().filter(|c| on && c.until > Instant::now()) else {
            s.code = None;
            return false;
        };
        let given: String = text.chars().filter(char::is_ascii_alphanumeric).take(20).collect::<String>().to_ascii_uppercase();
        let n = c.tries.entry(ip).or_default();
        *n += 1;
        let ok = *n <= TRIES && same(&c.text, &given);
        if ok {
            s.code = None;
        }
        ok
    }

    /// 是不是正在開放的點歌碼。用過還能用；同一個裝置打錯太多次就不收。
    fn welcomes(&self, ip: IpAddr, text: &str) -> bool {
        let mut s = lock(&self.s);
        let on = s.on;
        let Some(c) = s.party.as_mut().filter(|c| on && c.until > Instant::now()) else { return false };
        let given: String = text.chars().filter(char::is_ascii_alphanumeric).take(20).collect::<String>().to_ascii_uppercase();
        let n = c.tries.entry(ip).or_default();
        if *n >= TRIES {
            return false;
        }
        let ok = same(&c.text, &given);
        *n = if ok { 0 } else { *n + 1 };
        ok
    }

    /// 這個裝置把這組碼的次數用完了，之後打對也不算。
    fn worn(&self, ip: IpAddr) -> bool {
        lock(&self.s).code.as_ref().is_some_and(|c| c.tries.get(&ip).is_some_and(|n| *n >= TRIES))
    }
}

// ---------- 開關 ----------

async fn write(app: &Arc<App>) -> Result<()> {
    let me = app.clone();
    // 輪到自己寫的時候才取內容，先後交錯也不會把舊的寫回去
    app.db.write(move |db| crate::library::kv_set(db, "remote", &me.remote.saved())).await
}

/// 存不進去時在背景重試；不然撤銷過的手機、關掉的遙控，下次啟動又會回來。
async fn save(app: &Arc<App>) -> Result<()> {
    let r = write(app).await;
    if r.is_err() && !app.remote.unsaved.swap(true, Ordering::SeqCst) {
        let app = app.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                // 先清掉再寫：寫的途中才失敗的變更會自己再排一次，不會漏掉
                app.remote.unsaved.store(false, Ordering::SeqCst);
                if write(&app).await.is_ok() || app.remote.unsaved.swap(true, Ordering::SeqCst) {
                    break;
                }
            }
        });
    }
    r
}

/// 結束前還有沒存成的，再試最後一次。
pub async fn settle(app: &Arc<App>) {
    if app.remote.unsaved.load(Ordering::SeqCst) {
        if let Err(e) = write(app).await {
            crate::log(&format!("手機遙控的設定沒有存成：{e}"));
        }
    }
}

/// 依照設定開始聽。開不起來時記下原因，本機的功能不受影響。
pub async fn start(app: &Arc<App>) {
    let _one = app.remote.ops.lock().await;
    open(app).await;
}

async fn open(app: &Arc<App>) {
    let r = &app.remote;
    if !r.on() || lock(&r.s).stop.is_some() {
        return;
    }
    let first = lock(&r.s).chosen.unwrap_or(r.first);
    let mut got = TcpListener::bind((Ipv4Addr::UNSPECIFIED, first)).await;
    // 說的是選的那一個為什麼不行，不是最後試的那一個
    let why = got.as_ref().err().map(|e| refused(e, first));
    for port in (1..10).filter_map(|i| first.checked_add(i)) {
        if got.is_ok() {
            break;
        }
        got = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await;
    }
    let l = match got {
        Ok(l) => l,
        Err(e) => {
            crate::log(&format!("手機遙控無法開啟：{e}"));
            lock(&r.s).error = why;
            return;
        }
    };
    listen(app, l);
}

fn listen(app: &Arc<App>, l: TcpListener) {
    let r = &app.remote;
    let (stop, mut stopped) = watch::channel(false);
    {
        let mut s = lock(&r.s);
        (s.port, s.error, s.stop) = (l.local_addr().map_or(0, |a| a.port()), None, Some(stop));
    }
    let me = app.clone();
    let service = router(app.clone()).into_make_service_with_connect_info::<Way>();
    tokio::spawn(async move {
        let end = async move { drop(stopped.wait_for(|s| *s).await) };
        if let Err(e) = axum::serve(Door { l, open: Arc::default(), app: Arc::downgrade(&me) }, service).with_graceful_shutdown(end).await {
            crate::log(&format!("手機遙控中斷：{e}"));
        }
    });
}

pub fn close(app: &App) {
    let mut s = lock(&app.remote.s);
    if let Some(stop) = s.stop.take() {
        stop.send_replace(true);
    }
    (s.port, s.code) = (0, None);
    drop(s);
    app.remote.changed.send_modify(|n| *n += 1);
    app.remote.cut(None);
}

// ---------- 本機介面用的設定 ----------

pub async fn status(State(app): State<srv::Ctx>) -> srv::Reply {
    srv::ok(app.remote.view())
}

pub async fn switch(State(app): State<srv::Ctx>, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let on = b["on"].as_bool().ok_or_else(|| srv::bad("on"))?;
    let _one = app.remote.ops.lock().await;
    lock(&app.remote.s).on = on;
    if !on {
        leave(&app);
    }
    if on { open(&app).await } else { close(&app) }
    app.streams.tick();
    save(&app).await.map_err(srv::internal)?;
    srv::ok(app.remote.view())
}

/// 換連接埠。先占到新的才放掉舊的；占不到就維持原樣，手機不會因此斷線。
pub async fn port(State(app): State<srv::Ctx>, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let n = b["port"].as_u64().and_then(choice).ok_or_else(|| srv::error(StatusCode::BAD_REQUEST, "連接埠要在 1024 到 65535 之間"))?;
    let _one = app.remote.ops.lock().await;
    // Windows 上本機介面用著的連接埠也占得到，兩邊會搶
    if n == app.port {
        return Err(srv::error(StatusCode::CONFLICT, format!("連接埠 {n} 已被使用")));
    }
    if app.remote.on() && lock(&app.remote.s).port != n {
        let l = TcpListener::bind((Ipv4Addr::UNSPECIFIED, n)).await.map_err(|e| srv::error(StatusCode::CONFLICT, refused(&e, n)))?;
        close(&app);
        listen(&app, l);
    }
    lock(&app.remote.s).chosen = Some(n).filter(|n| *n != app.remote.first);
    save(&app).await.map_err(srv::internal)?;
    srv::ok(app.remote.view())
}

impl Remote {
    /// 手機可以連過來的位址，最不會變的排前面；沒有開放手機時是空的。
    pub(crate) fn bases(&self) -> Vec<Value> {
        let (port, host) = { let s = lock(&self.s); (s.port, s.host.clone()) };
        if port == 0 {
            return Vec::new();
        }
        let safe = host.map(|h| json!({"kind": "HTTPS", "url": format!("https://{h}"), "fixed": true}));
        safe.into_iter().chain(addresses().into_iter().map(|ip| json!({"kind": if tailscale(ip) { "Tailscale" } else { "區網" }, "url": format!("http://{ip}:{port}"), "fixed": tailscale(ip)}))).collect()
    }
}

/// 產生新的配對碼，舊的立刻失效。
pub async fn invite(State(app): State<srv::Ctx>, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let code = new_code().map_err(srv::internal)?;
    let port = {
        let mut s = lock(&app.remote.s);
        if s.port == 0 {
            return Err(srv::error(StatusCode::CONFLICT, s.error.clone().unwrap_or("手機遙控沒有開啟".into())));
        }
        s.code = Some(Code { text: code.clone(), until: Instant::now() + LIFE, tries: HashMap::new() });
        s.screen = b["screen"] == true;
        s.port
    };
    srv::ok(json!({"code": code, "seconds": LIFE.as_secs(), "links": links(&app, port, &code)}))
}

/// 帶著配對碼的網址與 QR code，每個位址一個。
fn links(app: &App, port: u16, code: &str) -> Vec<Value> {
    let host = lock(&app.remote.s).host.clone();
    let safe = host.map(|h| json!({"kind": "HTTPS", "url": format!("https://{h}"), "qr": qr(&format!("https://{h}/#{code}"))}));
    safe.into_iter().chain(addresses().into_iter().map(|ip| {
        json!({"kind": if tailscale(ip) { "Tailscale" } else { "區網" }, "url": format!("http://{ip}:{port}"), "qr": qr(&format!("http://{ip}:{port}/#{code}"))})
    })).collect()
}

/// 開放點歌，或全部收回。已經開著時給同一組碼。
pub async fn party(State(app): State<srv::Ctx>, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    if !b["on"].as_bool().ok_or_else(|| srv::bad("on"))? {
        leave(&app);
        return srv::ok(app.remote.view());
    }
    let new = new_code().map_err(srv::internal)?;
    let (port, code) = {
        let mut s = lock(&app.remote.s);
        if s.port == 0 {
            return Err(srv::error(StatusCode::CONFLICT, s.error.clone().unwrap_or("手機遙控沒有開啟".into())));
        }
        if s.party.as_ref().is_none_or(|c| c.until <= Instant::now()) {
            s.party = Some(Code { text: new, until: Instant::now() + PARTY, tries: HashMap::new() });
        }
        (s.port, s.party.as_ref().map(|c| c.text.clone()).unwrap_or_default())
    };
    srv::ok(json!({"code": code, "links": links(&app, port, &code)}))
}

/// 收回點歌：碼作廢，客人的連線馬上斷。
fn leave(app: &App) {
    let gone: Vec<i64> = {
        let mut s = lock(&app.remote.s);
        s.party = None;
        s.asked.clear();
        let gone = s.phones.iter().filter(|p| p.may(GUEST)).map(|p| p.id).collect();
        s.phones.retain(|p| !p.may(GUEST));
        gone
    };
    gone.into_iter().for_each(|id| drop_phone(app, id));
}

/// 客人點一首，排在最後面。
async fn asked(State(app): State<srv::Ctx>, paired: Option<axum::Extension<Paired>>, body: Bytes) -> srv::Reply {
    let Some(who) = paired.map(|p| p.0.0).filter(|id| app.remote.can(*id, GUEST)) else {
        return Err(srv::error(StatusCode::FORBIDDEN, "這支手機不是用點歌的 QR code 進來的"));
    };
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let id = b["id"].as_i64().ok_or_else(|| srv::bad("id"))?;
    if app.query(move |db| crate::library::tracks_by_id(db, &[id])).await.map_err(srv::internal)?.is_empty() {
        return Err(srv::not_found());
    }
    let (ids, at) = app.player.queue();
    let next = ids.get((at + 1).max(0) as usize..).unwrap_or_default();
    if next.contains(&id) {
        return Err(srv::error(StatusCode::CONFLICT, "這首已經在排隊了"));
    }
    {
        // 先記下再加：連按兩下不會都過
        let mut s = lock(&app.remote.s);
        let mine = s.asked.entry(who).or_default();
        mine.retain(|i| next.contains(i));
        if mine.len() >= WAITING {
            return Err(srv::error(StatusCode::CONFLICT, format!("你點的還有 {WAITING} 首沒播到，等一下再點")));
        }
        mine.push(id);
    }
    srv::queued(&app, vec![id], false).await
}

/// 關掉配對畫面時，還沒用的碼也作廢。
pub async fn cancel(State(app): State<srv::Ctx>) -> srv::Reply {
    lock(&app.remote.s).code = None;
    srv::ok(json!({"ok": true}))
}

pub async fn revoke(State(app): State<srv::Ctx>, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let id = b["id"].as_i64().ok_or_else(|| srv::bad("id"))?;
    lock(&app.remote.s).phones.retain(|p| p.id != id);
    drop_phone(&app, id);
    save(&app).await.map_err(srv::internal)?;
    srv::ok(app.remote.view())
}

/// 已經從清單拿掉的手機：連線、網址、播放位置一起收掉。
fn drop_phone(app: &App, id: i64) {
    app.remote.changed.send_modify(|n| *n += 1);
    app.remote.cut(Some(id));
    app.streams.forget(id, true, false);
    app.zones.forget(app, id);
}

/// 開放或收回「在手機播放」「下載」，或改成只顯示正在播的螢幕；只有電腦能改。
pub async fn allow(State(app): State<srv::Ctx>, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let id = b["id"].as_i64().ok_or_else(|| srv::bad("id"))?;
    {
        let mut s = lock(&app.remote.s);
        let p = s.phones.iter_mut().find(|p| p.id == id).ok_or_else(srv::not_found)?;
        if let Some(on) = b[SCREEN].as_bool() {
            p.can.retain(|c| c != SCREEN && c != CONTROL);
            p.can.push(if on { SCREEN } else { CONTROL }.into());
        }
        let screen = p.may(SCREEN);
        for what in [PLAY, DOWNLOAD, LISTS] {
            if let Some(on) = b[what].as_bool().filter(|_| !screen) {
                p.can.retain(|c| c != what);
                if on {
                    p.can.push(what.into());
                }
            }
        }
    }
    for (what, download) in [(PLAY, false), (DOWNLOAD, true)] {
        if b[what] == false {
            app.streams.forget(id, false, download);
            app.remote.cut(Some(id));
        }
    }
    if b[SCREEN].is_boolean() {
        // 連著的馬上斷開，重新連上時照新的權限
        app.streams.forget(id, true, false);
        app.remote.cut(Some(id));
    }
    app.zones.permit(&app, id);
    save(&app).await.map_err(srv::internal)?;
    srv::ok(app.remote.view())
}

/// 設定 `tailscale serve` 的主機名；空的就是不用。
pub async fn host(State(app): State<srv::Ctx>, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let text = b["host"].as_str().ok_or_else(|| srv::bad("host"))?;
    let host = if text.trim().is_empty() { None } else { Some(host_name(text).ok_or_else(|| srv::error(StatusCode::BAD_REQUEST, "主機名不正確"))?) };
    app.remote.host(&app, host).await.map_err(srv::internal)?;
    srv::ok(app.remote.view())
}

// ---------- 給手機的服務 ----------

type Open = Arc<Mutex<HashMap<IpAddr, usize>>>;

/// 限制連線數，並中斷沒有往來的連線；沒有配對的裝置不能一直佔著。
struct Door {
    l: TcpListener,
    open: Open,
    app: Weak<App>,
}

struct Link {
    s: TcpStream,
    ip: IpAddr,
    open: Open,
    quiet: Pin<Box<tokio::time::Sleep>>,
    wire: Arc<Wire>,
    /// 被切斷；完成之後設成 `None`
    cut: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl axum::serve::Listener for Door {
    type Io = Link;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Link, SocketAddr) {
        loop {
            let (s, peer) = axum::serve::Listener::accept(&mut self.l).await;
            let ip = peer.ip();
            let Some(app) = self.app.upgrade() else { continue };
            let most = if ip.is_loopback() && lock(&app.remote.s).host.is_some() { SERVED } else { LINKS.1 };
            let mut n = lock(&self.open);
            if !local(ip) || n.get(&ip).is_some_and(|x| *x >= most) || !app.remote.room() {
                continue;
            }
            *n.entry(ip).or_default() += 1;
            let (cut, mut heard) = watch::channel(false);
            let wire = Arc::new(Wire { phone: AtomicI64::new(0), cut, stream: AtomicBool::new(false) });
            lock(&app.remote.wires).push((ip, Arc::downgrade(&wire)));
            let cut: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move { drop(heard.wait_for(|x| *x).await) });
            return (Link { s, ip, open: self.open.clone(), quiet: Box::pin(tokio::time::sleep(QUIET)), wire, cut: Some(cut) }, peer);
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.l.local_addr()
    }
}

impl Link {
    /// 撤銷之後連線立刻作廢；對方沒在收資料、正卡著的時候也叫得醒。
    fn severed(&mut self, cx: &mut Context<'_>) -> bool {
        if self.cut.as_mut().is_some_and(|c| c.as_mut().poll(cx).is_ready()) {
            self.cut = None;
        }
        self.cut.is_none()
    }

    /// 沒有配對的，從連上開始算；一個字一個字慢慢送，不能一直佔著名額。
    fn overdue(&mut self, cx: &mut Context<'_>) -> bool {
        self.wire.phone.load(Ordering::SeqCst) == 0 && self.quiet.as_mut().poll(cx).is_ready()
    }

    fn stir(&mut self) {
        if self.wire.phone.load(Ordering::SeqCst) == 0 {
            return;
        }
        self.quiet.as_mut().reset(tokio::time::Instant::now() + if self.wire.stream.load(Ordering::SeqCst) { PAUSED } else { QUIET });
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let mut n = lock(&self.open);
        if let Some(x) = n.get_mut(&self.ip) {
            *x -= 1;
            if *x == 0 {
                n.remove(&self.ip);
            }
        }
    }
}

impl AsyncRead for Link {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        if self.severed(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::ConnectionAborted.into()));
        }
        if self.overdue(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::TimedOut.into()));
        }
        let r = Pin::new(&mut self.s).poll_read(cx, buf);
        if r.is_ready() {
            self.stir();
            return r;
        }
        self.quiet.as_mut().poll(cx).map(|()| Err(std::io::ErrorKind::TimedOut.into()))
    }
}

impl AsyncWrite for Link {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        if self.severed(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::ConnectionAborted.into()));
        }
        if self.overdue(cx) {
            return Poll::Ready(Err(std::io::ErrorKind::TimedOut.into()));
        }
        let r = Pin::new(&mut self.s).poll_write(cx, buf);
        if r.is_ready() {
            self.stir();
            return r;
        }
        self.quiet.as_mut().poll(cx).map(|()| Err(std::io::ErrorKind::TimedOut.into()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.s).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.s).poll_shutdown(cx)
    }
}

/// 這條連線的兩端。
#[derive(Clone, Copy)]
struct Ends {
    here: Option<SocketAddr>,
    peer: SocketAddr,
}

#[derive(Clone)]
struct Way {
    ends: Ends,
    wire: Arc<Wire>,
}

impl Connected<IncomingStream<'_, Door>> for Way {
    fn connect_info(s: IncomingStream<'_, Door>) -> Self {
        Self { ends: Ends { here: s.io().s.local_addr().ok(), peer: *s.remote_addr() }, wire: s.io().wire.clone() }
    }
}

/// 已配對的手機；本機的要求沒有這個標記。
#[derive(Clone, Copy)]
pub struct Paired(pub i64);

/// 手機實際的位址；經過 `tailscale serve` 時是它在 tailnet 裡的位址。
#[derive(Clone, Copy)]
pub struct Peer(pub IpAddr);

/// 手機能用的功能只有這裡和 `server::shared`；其他的一律沒有。
fn router(app: Arc<App>) -> Router {
    crate::zone::phone(crate::stream::routes(srv::shared().merge(crate::playlist_api::shared()).merge(crate::playlist_api::phone())))
        .route("/", get(home))
        .route("/pair", post(pair))
        .route("/api/editions/{id}", get(crate::upkeep::editions_of))
        .route("/api/guest/add", post(asked))
        .fallback(asset)
        .layer(DefaultBodyLimit::max(1 << 20))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

/// 螢幕能看的全部。它沒有控制權是這裡擋的，不是把按鈕藏起來；新加的路由預設都不行。
fn shows(m: &Method, path: &str) -> bool {
    m == Method::GET && (matches!(path, "/ws" | "/screen.js" | "/screen.css" | "/air.js") || ["/cover/", "/api/ext/lyrics/", "/api/ext/song/", "/api/ext/album/"].iter().any(|p| path.strip_prefix(p).is_some_and(|x| !x.contains('/'))))
}

/// 點歌的客人能用的全部；新加的路由預設都不行。
fn asks(m: &Method, path: &str) -> bool {
    m == Method::GET && (matches!(path, "/ws" | "/guest.js" | "/guest.css" | "/api/search" | "/api/queue") || path.strip_prefix("/cover/").is_some_and(|x| !x.contains('/'))) || m == Method::POST && path == "/api/guest/add"
}

/// 螢幕問的是不是正在播的歌、它的專輯。換歌的那一刻可能還在問前一首，所以也給。
async fn playing(app: &Arc<App>, path: &str) -> bool {
    let Some((kind, id)) = path.strip_prefix("/api/ext/").and_then(|p| p.split_once('/')) else { return true };
    let Ok(id) = id.parse::<i64>() else { return false };
    if let Some(now) = app.player.state()["track"].as_i64() {
        app.remote.showed(now);
    }
    let songs = *lock(&app.remote.shown);
    if kind != "album" {
        return songs.contains(&id);
    }
    app.query(move |db| {
        let all = crate::library::tracks_by_id(db, &songs)?;
        Ok(all.iter().any(|t| t["album_id"] == id))
    }).await.unwrap_or(false)
}

async fn guard(State(app): State<srv::Ctx>, ConnectInfo(way): ConnectInfo<Way>, mut req: Request, next: Next) -> Response {
    let ends = way.ends;
    let host = lock(&app.remote.s).host.clone();
    let through = served(host.as_deref(), ends, req.headers());
    // 其他情形，網址只能是這條連線實際連到的位址；網域名稱一律不收，DNS rebinding 就沒有作用
    let direct = srv::same_site(req.headers(), &[ends.here.map(|a| a.to_string()).unwrap_or_default()]);
    if !app.remote.on() || !local(ends.peer.ip()) || !(through.is_some() || direct) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.method() == Method::POST && !srv::is_json(req.headers()) {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    let path = req.uri().path().to_string();
    let path = path.as_str();
    // 串流的網址本身就是憑證，由 `stream::serve` 檢查
    let stream = path.starts_with("/stream/");
    let open = matches!((req.method(), path), (&Method::GET, "/" | "/pair.js" | "/remote.css" | "/style.css" | "/look.js" | "/lang-zh-Hans.js" | "/lang-ja.js" | "/lang-en.js" | "/shelf.css" | "/plain.css" | "/lang.css" | "/icon.svg" | "/icon.png" | "/phone.webmanifest") | (&Method::POST, "/pair")) || stream;
    let out = || srv::protect(srv::error(StatusCode::UNAUTHORIZED, "沒有配對"), false);
    // 串流一律算在網址的主人身上，撤銷那支手機時才切得到
    let who = path.strip_prefix("/stream/").map_or_else(|| app.remote.who(req.headers()), |id| app.streams.owner(id));
    // 先記下這條連線是誰的再確認一次；撤銷不論發生在哪一步都切得斷
    way.wire.phone.store(who.unwrap_or(0), Ordering::SeqCst);
    way.wire.stream.store(stream && who.is_some(), Ordering::SeqCst);
    let (screen, guest) = (|id| app.remote.can(id, SCREEN), |id| app.remote.can(id, GUEST));
    match who {
        Some(id) if !app.remote.valid(id) => return out(),
        // 和沒有配對的一樣回答：剛改成螢幕的手機，畫面會自己重新整理，換成該看的
        Some(id) if screen(id) && (stream || req.method() != Method::GET || !open && !shows(req.method(), path)) => return out(),
        Some(id) if screen(id) && !playing(&app, path).await => return out(),
        Some(id) if guest(id) && (stream || !(open && req.method() == Method::GET) && !asks(req.method(), path)) => return out(),
        Some(id) => drop(req.extensions_mut().insert(Paired(id))),
        // 找不到主人的串流一律拒絕：網址換個寫法繞過這裡的話，撤銷時會切不到
        None if stream => return srv::protect(srv::not_found(), false),
        None if open => {}
        None => return out(),
    }
    app.touch();
    if through.is_some() && who.is_some() {
        lock(&app.remote.s).through = Some(now());
    }
    req.extensions_mut().insert(Peer(through.unwrap_or(ends.peer.ip()).to_canonical()));
    req.extensions_mut().insert(Safe(through.is_some()));
    let cached = path.starts_with("/cover/") || stream;
    let squeeze = (req.method() == Method::GET && !cached && accepts_gzip(req.headers())).then(|| req.headers().clone());
    if req.method() == Method::POST {
        // 內容可以拖著慢慢送；收齊之後再看一次，撤銷或關掉之前開的頭才不會之後生效
        let (head, body) = req.into_parts();
        let Ok(Ok(body)) = tokio::time::timeout(SEND, axum::body::to_bytes(body, 1 << 20)).await else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if !app.remote.on() || who.is_some_and(|id| !app.remote.valid(id) || screen(id) || guest(id) && !asks(&Method::POST, head.uri.path())) {
            return out();
        }
        req = Request::from_parts(head, body.into());
    }
    let mut r = srv::finish(req, next).await;
    // 內部錯誤可能帶有檔案路徑，不送到手機
    if r.status().is_server_error() && r.status() != StatusCode::INSUFFICIENT_STORAGE {
        r = srv::error(r.status(), "操作失敗");
    }
    if let Some(h) = squeeze {
        r = gzip(r, &h).await;
    }
    let mut r = srv::protect(r, cached);
    // 離線播放與預先載入的內容在手機自己的記憶體裡
    r.headers_mut().insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    r
}

fn accepts_gzip(h: &HeaderMap) -> bool {
    h.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()).is_some_and(|v| v.split(',').any(|x| {
        let (name, q) = x.split_once(';').unwrap_or((x, ""));
        name.trim() == "gzip" && !matches!(q.trim().strip_prefix("q=").and_then(|q| q.parse::<f32>().ok()), Some(q) if q == 0.0)
    }))
}

/// 清單與畫面壓縮後再送，五萬首的專輯清單只剩七分之一；行動網路上差好幾秒。和手機存著的一樣時不送。
async fn gzip(r: Response, asked: &HeaderMap) -> Response {
    let text = r.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| ["application/json", "text/", "image/svg"].iter().any(|k| t.starts_with(k)));
    if !text || r.status() != StatusCode::OK || r.headers().contains_key(header::CONTENT_ENCODING) {
        return r;
    }
    let (mut head, body) = r.into_parts();
    let Ok(plain) = axum::body::to_bytes(body, usize::MAX).await else { return StatusCode::INTERNAL_SERVER_ERROR.into_response() };
    head.headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    if !head.headers.contains_key(header::ETAG) {
        let tag = srv::mark(&plain);
        let same = srv::has(asked, &tag);
        head.headers.insert(header::ETAG, tag);
        if same {
            head.status = StatusCode::NOT_MODIFIED;
            head.headers.remove(header::CONTENT_LENGTH);
            return Response::from_parts(head, axum::body::Body::empty());
        }
    }
    if plain.len() < 1024 {
        return Response::from_parts(head, plain.into());
    }
    let raw = plain.clone();
    let small = tokio::task::spawn_blocking(move || {
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut z, &raw).and_then(|_| z.finish())
    }).await;
    let Ok(Ok(small)) = small else { return Response::from_parts(head, plain.into()) };
    head.headers.remove(header::CONTENT_LENGTH);
    head.headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    Response::from_parts(head, small.into())
}

/// 這個要求有沒有經過 HTTPS。
#[derive(Clone, Copy)]
pub struct Safe(pub bool);

const CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; media-src 'self' blob:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

async fn home(State(app): State<srv::Ctx>, paired: Option<axum::Extension<Paired>>, headers: HeaderMap) -> Response {
    let page: String = match paired {
        // 更新 Rondo 之後，一直開著的螢幕看這個版本號重新載入
        Some(p) if app.remote.can(p.0.0, SCREEN) => include_str!("../../web/screen.html").replace("{version}", env!("CARGO_PKG_VERSION")),
        Some(p) if app.remote.can(p.0.0, GUEST) => include_str!("../../web/guest.html").into(),
        Some(_) => include_str!("../../web/remote.html").replace("{files}", files()),
        None => include_str!("../../web/pair.html").into(),
    };
    srv::file(&headers, "text/html; charset=utf-8", page)
}

/// 手機頁面全部檔案的記號，寫在首頁裡：和上次一樣時，手機就用自己存著的，不必一個一個來問。用到哪些檔案照 phone-sw.js 的找法。
fn files() -> &'static str {
    static ALL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        let name = regex::Regex::new(r#"["'][.]?(/[\w-]+[.](?:js|css|svg|png|webmanifest))["']"#).expect("固定的格式");
        let (mut names, mut n, mut sum) = (vec!["/phone.js".to_string()], 0, Sha256::new());
        let follow = |text: &[u8], names: &mut Vec<String>| {
            for m in name.captures_iter(&String::from_utf8_lossy(text)) {
                if !names.iter().any(|x| *x == m[1]) {
                    names.push(m[1].into());
                }
            }
        };
        follow(include_bytes!("../../web/remote.html"), &mut names);
        while let Some(path) = names.get(n).cloned() {
            n += 1;
            if let Some((kind, data)) = part(&path) {
                sum.update(path.as_bytes());
                sum.update((data.len() as u64).to_le_bytes());
                sum.update(data);
                if kind.starts_with("text/javascript") {
                    follow(data, &mut names);
                }
            }
        }
        hex(&sum.finalize()[..8])
    })
}

fn part(path: &str) -> Option<(&'static str, &'static [u8])> {
    Some(match path {
        "/pair.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/pair.js")),
        "/screen.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/screen.js")),
        "/guest.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/guest.js")),
        "/guest.css" => ("text/css; charset=utf-8", include_bytes!("../../web/guest.css")),
        "/screen.css" => ("text/css; charset=utf-8", include_bytes!("../../web/screen.css")),
        "/remote.css" => ("text/css; charset=utf-8", include_bytes!("../../web/remote.css")),
        "/phone.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone.js")),
        "/phone-engine.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone-engine.js")),
        "/phone-store.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone-store.js")),
        "/phone-library.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone-library.js")),
        "/phone-drag.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone-drag.js")),
        "/phone-find.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone-find.js")),
        "/phone-log.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone-log.js")),
        "/phone-sw.js" => ("text/javascript; charset=utf-8", include_bytes!("../../web/phone-sw.js")),
        "/phone.css" => ("text/css; charset=utf-8", include_bytes!("../../web/phone.css")),
        "/phone.webmanifest" => ("application/manifest+json", include_bytes!("../../web/phone.webmanifest")),
        "/icon.png" => ("image/png", include_bytes!("../../web/icon.png")),
        "/index.html" | "/phone-settings.js" | "/tidy.js" | "/stickers.js" | "/quiz.js" | "/chain.js" | "/alarm.js" | "/season.js" => return None,
        _ => return srv::part(path),
    })
}

async fn asset(req: Request) -> Response {
    srv::give(&req, part(req.uri().path()))
}

async fn pair(State(app): State<srv::Ctx>, safe: axum::Extension<Safe>, peer: axum::Extension<Peer>, ConnectInfo(way): ConnectInfo<Way>, headers: HeaderMap, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let screen = lock(&app.remote.s).screen;
    let guest = app.remote.welcomes(peer.0.0, b["code"].as_str().unwrap_or_default());
    if guest && app.remote.who(&headers).is_some() {
        // 自己的手機掃了點歌的 QR code，還是原來能做的事
        return srv::ok(json!({"ok": true}));
    }
    if !guest && !app.remote.redeem(peer.0.0, b["code"].as_str().unwrap_or_default()) {
        let why = if app.remote.worn(peer.0.0) { "打錯太多次。請在電腦上關掉配對畫面再打開，改用新的配對碼" } else { "配對碼不正確或已過期" };
        return Err(srv::error(StatusCode::FORBIDDEN, why));
    }
    let token = hex(&random::<32>().map_err(srv::internal)?);
    let agent = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let mut gone = None;
    {
        let mut s = lock(&app.remote.s);
        // 同一支手機重新配對，換掉原本的
        if let Some(old) = Remote::token(&headers).map(hash) {
            gone = s.phones.iter().find(|p| same(&p.hash, &old)).map(|p| p.id);
            s.phones.retain(|p| !same(&p.hash, &old));
        }
        let same_kind = s.phones.iter().filter(|p| p.may(GUEST) == guest).count();
        if guest && same_kind >= GUESTS {
            return Err(srv::error(StatusCode::CONFLICT, "點歌的人太多了"));
        }
        if !guest && same_kind >= PHONES {
            return Err(srv::error(StatusCode::CONFLICT, "配對的手機太多了"));
        }
        // 編號不重複使用，撤銷過的不會因此復活
        let id = s.phones.iter().map(|p| p.id).max().unwrap_or(0).max(now() as i64) + 1;
        // iPad 的 Safari 說自己是 Mac，看有沒有觸控才分得出來
        let name = if b["pad"] == true && desk(agent) == Some("Mac Safari") { "iPad".into() } else { phone_name(agent) };
        s.phones.push(Phone { id, name, hash: hash(&token), added: now(), seen: now(), can: vec![if guest { GUEST } else if screen { SCREEN } else { CONTROL }.into()] });
    }
    if let Some(id) = gone {
        // 這個要求自己的連線不能切斷，回覆還沒送出去
        way.wire.phone.store(0, Ordering::SeqCst);
        drop_phone(&app, id);
    }
    save(&app).await.map_err(srv::internal)?;
    if !guest {
        app.broadcast(&json!({"type": "remote"}));
    }
    // App 自己保管權杖；網頁一律放在網頁程式讀不到的 Cookie
    if b["app"] == true {
        return srv::ok(json!({"ok": true, "token": token}));
    }
    let mut r = srv::ok(json!({"ok": true}))?;
    let cookie = format!("rondo={token}; Path=/; Max-Age=34560000; HttpOnly; SameSite=Strict{}", if safe.0 .0 { "; Secure" } else { "" });
    r.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).map_err(|e| srv::internal(e.to_string()))?);
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_only_when_asked() {
        let ask = |t: &'static str| accepts_gzip(&HeaderMap::from_iter([(header::ACCEPT_ENCODING, HeaderValue::from_static(t))]));
        assert!(ask("gzip, deflate, br") && ask("br;q=1, gzip;q=0.5"));
        assert!(!ask("br") && !ask("gzip;q=0") && !accepts_gzip(&HeaderMap::new()));
    }

    /// 每隔一陣子送一個字，沒有配對的也不能一直佔著連線；配對過的不受影響。
    #[tokio::test(start_paused = true)]
    async fn strangers_cannot_hold_a_link_by_dripping() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (phone, stays) in [(0, false), (7, true)] {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut far = TcpStream::connect(l.local_addr().unwrap()).await.unwrap();
            let (s, peer) = l.accept().await.unwrap();
            let wire = Arc::new(Wire { phone: AtomicI64::new(phone), cut: watch::channel(false).0, stream: AtomicBool::new(false) });
            let open = Open::default();
            lock(&open).insert(peer.ip(), 1);
            let mut near = Link { s, ip: peer.ip(), open, quiet: Box::pin(tokio::time::sleep(QUIET)), wire, cut: Some(Box::pin(std::future::pending())) };
            let mut n = 0;
            for _ in 0..10 {
                far.write_all(b"a").await.unwrap();
                n += usize::from(near.read_u8().await.is_ok());
                tokio::time::advance(Duration::from_secs(30)).await;
            }
            assert_eq!(n == 10, stays, "{phone}：{n}");
        }
    }

    #[test]
    fn only_nearby_addresses() {
        for (ip, ok) in [("192.168.1.5", true), ("10.0.0.2", true), ("172.20.1.1", true), ("172.32.0.1", false), ("100.64.0.1", true), ("100.127.255.1", true), ("100.128.0.1", false),
                         ("8.8.8.8", false), ("127.0.0.1", true), ("::ffff:192.168.1.5", true), ("::ffff:8.8.8.8", false), ("2001:db8::1", false)] {
            assert_eq!(local(ip.parse().unwrap()), ok, "{ip}");
        }
    }

    #[test]
    fn only_the_configured_host_through_tailscale() {
        for (text, want) in [("pc.tail1234.ts.net", Some("pc.tail1234.ts.net")), (" https://PC.tail1234.ts.net/ ", Some("pc.tail1234.ts.net")), ("pc.tail1234.ts.net:443", Some("pc.tail1234.ts.net")),
                             ("pc.tail1234.ts.net:8443", Some("pc.tail1234.ts.net:8443")), ("ts.net", None), ("x.ts.net", None), ("pc.tail1234.ts.net.evil.com", None), ("evil.com", None), ("pc.tail1234.ts.net/x", None),
                             ("*.tail1234.ts.net", None), ("pc..ts.net", None), ("a@pc.tail1234.ts.net", None), ("pc.tail1234.ts.net:0", None), ("pc.tail1234.ts.net:08", None), ("pc.tail1234.ts.net.", None), ("127.0.0.1", None)] {
            assert_eq!(host_name(text).as_deref(), want, "{text}");
        }
        let me = "pc.tail1234.ts.net";
        let ends = |here: &str, peer: &str| Ends { here: Some(here.parse().unwrap()), peer: peer.parse().unwrap() };
        let inside = ends("127.0.0.1:7475", "127.0.0.1:5000");
        let head = |l: &[(&'static str, &str)]| l.iter().map(|(k, v)| (header::HeaderName::from_static(k), HeaderValue::from_str(v).unwrap())).collect::<HeaderMap>();
        let good = [("host", me), ("x-forwarded-for", "100.90.1.2")];
        let ok = |ends, l: &[(&'static str, &str)]| served(Some(me), ends, &head(l)).is_some();
        assert!(ok(inside, &good) && ok(inside, &[good[0], good[1], ("origin", "https://pc.tail1234.ts.net")]) && ok(inside, &[good[0], ("x-forwarded-for", "fd7a:115c:a1e0::5")]));
        assert!(served(None, inside, &head(&good)).is_none(), "沒有設定");
        assert!(!ok(ends("192.168.1.5:7475", "192.168.1.9:5000"), &good) && !ok(ends("192.168.1.5:7475", "127.0.0.1:5000"), &good), "區網直接連進來的不能冒充");
        for bad in [vec![("host", "evil.com"), good[1]], vec![("host", "pc.tail1234.ts.net:7475"), good[1]], vec![good[0]], vec![good[0], ("x-forwarded-for", "8.8.8.8")], vec![good[0], ("x-forwarded-for", "192.168.1.9")],
                    vec![good[0], ("x-forwarded-for", "100.90.1.2, 8.8.8.8")], vec![good[0], good[1], ("tailscale-funnel-request", "?1")], vec![good[0], good[1], ("origin", "https://evil.com")],
                    vec![good[0], good[1], ("origin", "http://pc.tail1234.ts.net")], vec![good[0], good[1], ("origin", "null")]] {
            assert!(!ok(inside, &bad), "{bad:?}");
        }
        let mut twice = head(&good);
        twice.append(header::HOST, HeaderValue::from_static("evil.com"));
        assert!(served(Some(me), inside, &twice).is_none());
    }

    #[test]
    fn codes_expire_and_run_out() {
        let r = Remote::new(Some(json!({"on": true})), 0);
        let set = |until| lock(&r.s).code = Some(Code { text: "ABCD2345".into(), until, tries: HashMap::new() });
        let ip = IpAddr::from([192, 168, 1, 2]);
        let later = Instant::now() + LIFE;
        assert!(!r.redeem(ip, "ABCD2345"), "還沒產生");
        set(later);
        assert!(r.redeem(ip, "abcd-2345") && !r.redeem(ip, "ABCD2345"), "只能用一次");
        set(Instant::now());
        assert!(!r.redeem(ip, "ABCD2345"), "過期");
        set(later);
        (0..TRIES).for_each(|_| assert!(!r.redeem(ip, "AAAAAAAA")));
        assert!(!r.redeem(ip, "ABCD2345"), "錯太多次就作廢");
        let (a, b) = (new_code().unwrap(), new_code().unwrap());
        assert!(a != b && a.len() == 8 && a.bytes().all(|c| LETTERS.contains(&c)));
    }

    #[test]
    fn a_stranger_cannot_use_up_the_code() {
        let r = Remote::new(Some(json!({"on": true})), 0);
        let (me, other) = (IpAddr::from([192, 168, 1, 2]), IpAddr::from([192, 168, 1, 3]));
        lock(&r.s).code = Some(Code { text: "ABCD2345".into(), until: Instant::now() + LIFE, tries: HashMap::new() });
        (0..50).for_each(|_| assert!(!r.redeem(other, "x")));
        assert!(!r.redeem(other, "ABCD2345"), "猜太多次的裝置，猜中也不算");
        assert!(r.redeem(me, "ABCD2345"), "別的裝置亂猜，不能讓手機配不成");
    }

    #[tokio::test]
    async fn a_change_that_fails_during_a_retry_is_kept() {
        let Some(mpv) = crate::player::find_mpv() else {
            assert!(std::env::var_os("RONDO_REQUIRE").is_none(), "找不到 mpv");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let app = App::start(srv::Config { data: tmp.path().into(), mpv, null_audio: true, idle_exit: None, web: Arc::new(crate::ext::net::Nowhere), remote_port: 0 }, 0).await.unwrap();
        fn full(db: &rusqlite::Connection) -> Result<()> {
            db.execute_batch("CREATE TRIGGER full BEFORE INSERT ON kv WHEN NEW.k='remote' BEGIN SELECT RAISE(ABORT,'x'); END").map_err(|e| e.to_string())
        }
        fn free(db: &rusqlite::Connection) -> Result<()> {
            db.execute_batch("DROP TRIGGER full").map_err(|e| e.to_string())
        }
        app.db.write(full).await.unwrap();
        lock(&app.remote.s).on = true;
        assert!(save(&app).await.is_err());
        // 讓背景重試排在佇列裡等，成功之後緊接著又有一筆失敗
        let (go, gate) = std::sync::mpsc::channel::<()>();
        app.db.post(move |db| { let _ = gate.recv(); free(db) });
        tokio::time::sleep(Duration::from_millis(2500)).await;
        tokio::task::yield_now().await;
        let me = app.clone();
        app.db.post(move |db| { lock(&me.remote.s).on = false; full(db) });
        let mut late = std::pin::pin!(save(&app));
        tokio::select! { biased; _ = &mut late => panic!("還沒輪到"), () = std::future::ready(()) => {} }
        let (done, end) = std::sync::mpsc::channel();
        app.db.post(move |_| done.send(()).map_err(|e| e.to_string()));
        go.send(()).unwrap();
        end.recv().unwrap();
        assert!(late.await.is_err());
        app.db.write(free).await.unwrap();
        for _ in 0..50 {
            if app.db.read(|db| Ok(crate::library::kv_get(db, "remote"))).unwrap().unwrap()["on"] == false {
                return app.player.stop().await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("後來的變更沒有補存");
    }

    #[test]
    fn names_and_tokens() {
        assert_eq!(phone_name("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)"), "iPhone");
        assert_eq!(phone_name("Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit"), "Pixel 9");
        assert_eq!(phone_name("Mozilla/5.0 (Linux; Android 10; K) AppleWebKit"), "Android");
        assert_eq!(phone_name("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15"), "Mac Safari");
        assert_eq!(phone_name("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36"), "Mac Chrome");
        assert_eq!(phone_name("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36"), "Windows");
        let token = "a".repeat(64);
        let r = Remote::new(Some(json!({"on": true, "phones": [{"id": 7, "name": "x", "hash": hash(&token), "added": 1.0, "seen": 1.0, "can": ["control"]}]})), 0);
        let with = |c: &str| HeaderMap::from_iter([(header::COOKIE, HeaderValue::from_str(c).unwrap())]);
        assert_eq!(r.who(&with(&format!("a=1; rondo={token}"))), Some(7));
        assert_eq!((r.who(&with(&format!("rondo={}", hash(&token)))), r.who(&with("rondo=")), r.who(&HeaderMap::new())), (None, None, None));
        lock(&r.s).on = false;
        assert!(r.who(&with(&format!("rondo={token}"))).is_none() && !r.valid(7));
        assert!(!r.saved().to_string().contains(&token));
    }

    /// 手機離線時只有存下來的檔案；少一個，整個畫面就打不開。
    /// 手機自己在播時，每個動作都要由手機處理，或明講交給電腦；漏掉的會讓按鈕沒有反應。
    #[test]
    fn the_phone_answers_every_action() {
        let quoted = |s: &str, q: char| s.split(q).skip(1).step_by(2).map(str::to_string).collect::<Vec<_>>();
        let between = |s: &'static str, a: &str, b: &str| -> &'static str { s.split_once(a).unwrap().1.split_once(b).unwrap().0 };
        let all = quoted(between(include_str!("server.rs"), "const PHONE_ACTIONS:", "];").split_once('=').unwrap().1, '"');
        let own = between(include_str!("../../web/phone-engine.js"), "export const acts = {", "\n}");
        let computer = quoted(between(include_str!("../../web/phone.js"), "const COMPUTER = [", "]"), '\'');
        assert!(all.len() > 10 && computer.len() == 2);
        for a in all {
            assert!(computer.contains(&a) || own.lines().any(|l| l.trim_start().trim_start_matches("async ").starts_with(&format!("{a}("))), "手機自己在播時沒有處理 {a}：寫進 phone-engine.js 的 acts，或 phone.js 的 COMPUTER");
        }
    }

    #[test]
    fn the_phone_keeps_every_file_it_needs() {
        let web = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../web");
        let read = |f: &str| std::fs::read_to_string(web.join(f)).unwrap();
        let used = regex::Regex::new(r#"(?:from|import\(|href=|src=)\s*["'](?:\./|/)([\w-]+\.(?:js|css|svg|png|webmanifest))["']"#).unwrap();
        // phone-sw.js 自己找引用；拿它的規則走一遍，要和這裡找到的一樣
        let sw = read("phone-sw.js");
        let rule = |name: &str| {
            let line = sw.lines().find_map(|l| l.strip_prefix(&format!("const {name} = /"))).unwrap();
            regex::Regex::new(&line[..line.rfind('/').unwrap()].replace("\\/", "/")).unwrap()
        };
        let (uses, file) = (rule("USES"), rule("FILE"));
        let (mut todo, mut kept) = (vec!["remote.html".to_string()], std::collections::BTreeSet::new());
        while let Some(f) = todo.pop() {
            for m in uses.captures_iter(&read(&f)) {
                let path = m.get(1).or(m.get(2)).unwrap().as_str();
                if path != "/phone-settings.js" && file.is_match(path) && kept.insert(path[1..].to_string()) && path.ends_with(".js") {
                    todo.push(path[1..].to_string());
                }
            }
        }
        let (mut todo, mut seen) = (vec!["remote.html".to_string()], std::collections::BTreeSet::new());
        while let Some(f) = todo.pop() {
            for m in used.captures_iter(&read(&f)) {
                // 只有電腦上會用到，手機拿不到
                if !["phone-settings.js", "tidy.js", "stickers.js", "quiz.js", "chain.js", "alarm.js", "season.js"].contains(&&m[1]) && seen.insert(m[1].to_string()) && m[1].ends_with(".js") {
                    todo.push(m[1].to_string());
                }
            }
        }
        assert!(seen.contains("phone-engine.js"), "{seen:?}");
        let lost: Vec<_> = seen.difference(&kept).collect();
        assert!(lost.is_empty(), "phone-sw.js 沒有存：{lost:?}");
    }
}
