//! 在區域網路找播放機（SSDP）。
//!
//! 每張網卡都送 M-SEARCH：只從預設的那張送，插著 VPN、虛擬網卡的電腦會找不到。
//! 問 OpenHome 的 Product 與 Playlist，也問一般的 MediaRenderer（有的韌體只回這個），
//! 再讀每一台的描述檔，留下有 OpenHome Playlist 的。

use crate::http::{self, Url};
use crate::{Device, Error, Result};
use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{sleep_until, Instant};

pub const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);

/// 要找的類型。寫第 1 版，新版的也會回
const KINDS: [&str; 3] =
    ["urn:av-openhome-org:service:Product:1", "urn:av-openhome-org:service:Playlist:1", "urn:schemas-upnp-org:device:MediaRenderer:1"];
/// 第幾毫秒各送一次。UDP 會掉，Wi-Fi 上的多播更常掉
const ROUNDS: [u64; 5] = [0, 300, 900, 1800, 3000];
/// 最多看幾個不同的描述檔、其中同一個位址幾個、用幾張網卡
const MANY: usize = 128;
const EACH: usize = 16;
const CARDS: usize = 16;
/// 上次的網址這麼久還沒有回答，就同時在網路上找
const HEAD: Duration = Duration::from_millis(700);

#[derive(Debug, Clone)]
pub struct Search {
    /// 等多久。播放機照規格可以晚一兩秒才回
    pub wait: Duration,
    /// 讀一份描述檔最多多久
    pub read: Duration,
    /// 送到哪裡。平常不用改，測試用
    pub to: SocketAddrV4,
    /// 從哪些網卡送；空的就是全部
    pub from: Vec<Ipv4Addr>,
}

impl Default for Search {
    fn default() -> Self {
        Search { wait: Duration::from_secs(4), read: Duration::from_secs(4), to: GROUP, from: Vec::new() }
    }
}

/// 找全部，等到時間到，照名字排。同一台（`udn` 與位址都相同）只列一次；
/// 兩個位址報同一個 `udn` 時兩台都列：可能是一台有兩張網卡，也可能是有人照抄編號
pub async fn find(s: &Search) -> Vec<Device> {
    let mut all = look(s, Aim::All, |_| false).await;
    all.sort_by(|a, b| (&a.name, &a.udn).cmp(&(&b.name, &b.udn)));
    all
}

/// 和 [`find`] 一樣，但找到一台就先給一台；`each` 回 `true` 就不再找
pub async fn find_each(s: &Search, each: impl FnMut(&Device) -> bool) -> Vec<Device> {
    look(s, Aim::All, each).await
}

/// 直接用描述檔的網址，或主機名稱、IP 開。
///
/// IP 的話單播 M-SEARCH 過去；有的播放機只聽多播，所以同時也多播，只收那個位址的回答。
/// 給的網址不是描述檔（例如它的設定網頁）時，改用裡面的主機找。
pub async fn at(place: &str, s: &Search) -> Result<Device> {
    let place = place.trim();
    let mut first = None;
    let host = if place.contains("://") {
        let url = Url::parse(place).ok_or(Error::Bad("網址"))?;
        match Device::open(&url, s.read).await {
            Ok(d) => return Ok(d),
            Err(e) => first = Some(e),
        }
        url.host
    } else {
        // 「192.168.1.20:12345」「192.168.1.20/」也收
        let url = Url::parse(&format!("http://{place}")).ok_or(Error::Bad("位址"))?;
        url.host
    };
    let ip = tokio::time::timeout(s.read, http::lookup(&host)).await.map_err(|_| Error::Timeout)??;
    let found = look(s, Aim::Only(ip), |_| true).await;
    found.into_iter().next().ok_or(first.unwrap_or(Error::Timeout))
}

/// 找回認得的那一台：先試上次的描述檔網址，不在了再用 `udn` 找一遍，誰先回答就是誰。
/// `udn` 誰都能照抄，要把東西交給它的話用 [`back`]
pub async fn again(udn: &str, last: Option<&Url>, s: &Search) -> Option<Device> {
    if let Some(url) = last {
        if let Ok(d) = Device::open(url, s.read).await {
            if d.udn == udn {
                return Some(d);
            }
        }
    }
    look(s, Aim::All, |d| d.udn == udn).await.into_iter().find(|d| d.udn == udn)
}

/// 和 [`again`] 一樣，但只認原本的位址；埠可以換（重開後常常不同）。
/// 別的位址報同一個 `udn` 時叫 `other`，不會回傳它
pub async fn back(udn: &str, last: &Url, s: &Search, mut other: impl FnMut(&Device)) -> Option<Device> {
    let ip = last.ip()?;
    let mut open = std::pin::pin!(Device::open(last, s.read));
    let right = |r: Result<Device>| r.ok().filter(|d| d.udn == udn);
    let first = tokio::time::timeout(HEAD, &mut open).await;
    let mut waiting = first.is_err();
    if let Some(d) = first.ok().and_then(right) {
        return Some(d);
    }
    let mut look = std::pin::pin!(look(s, Aim::Also(ip), |d| {
        if d.udn == udn && d.ip != IpAddr::V4(ip) {
            other(d);
        }
        d.udn == udn && d.ip == IpAddr::V4(ip)
    }));
    loop {
        tokio::select! {
            r = &mut open, if waiting => {
                waiting = false;
                if let Some(d) = right(r) {
                    return Some(d);
                }
            }
            all = &mut look => return all.into_iter().find(|d| d.udn == udn && d.ip == IpAddr::V4(ip)),
        }
    }
}

/// 收誰的回答。描述檔一律只向回答的那一台拿：網址指到別台的，等於替對方去敲別人的門
#[derive(Clone, Copy)]
enum Aim {
    /// 同一個網段的
    All,
    /// 只收這個位址；可以在別的網段
    Only(Ipv4Addr),
    /// 同一個網段的，再加上這個位址
    Also(Ipv4Addr),
}

/// 兩個位址在不在同一個網段
fn near(a: Ipv4Addr, mask: Ipv4Addr, b: Ipv4Addr) -> bool {
    u32::from(a) & u32::from(mask) == u32::from(b) & u32::from(mask)
}

async fn look(s: &Search, aim: Aim, mut each: impl FnMut(&Device) -> bool) -> Vec<Device> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    // 放手時全部停掉
    let mut asking = JoinSet::new();
    for card in cards(&s.from) {
        let mut to = vec![s.to];
        if let Aim::Only(ip) | Aim::Also(ip) = aim {
            to.insert(0, SocketAddrV4::new(ip, s.to.port()));
        }
        asking.spawn(ask(card, to, s.wait, tx.clone()));
    }
    drop(tx);
    let end = Instant::now() + s.wait;
    let mut seen: HashSet<Url> = HashSet::new();
    let mut reading: JoinSet<(Url, Result<Device>)> = JoinSet::new();
    let mut found: Vec<Device> = Vec::new();
    loop {
        tokio::select! {
            Some((url, from, card)) = rx.recv() => {
                let here = near(card.0, card.1, from);
                let ok = url.ip() == Some(from) && match aim {
                    Aim::All => here,
                    Aim::Only(ip) => from == ip,
                    Aim::Also(ip) => from == ip || here,
                };
                // 一台裝置自稱一百台時，別台還排得進來
                if ok && seen.len() < MANY && seen.iter().filter(|u| u.host == url.host).count() < EACH && seen.insert(url.clone()) {
                    let wait = s.read;
                    reading.spawn(async move { let d = Device::open(&url, wait).await; (url, d) });
                }
            }
            Some(done) = reading.join_next() => match done {
                Ok((_, Ok(d))) => {
                    if !found.iter().any(|f| f.udn == d.udn && f.ip == d.ip) {
                        let stop = each(&d);
                        found.push(d);
                        if stop {
                            return found;
                        }
                    }
                }
                // 連不到的，它下次再回答時再試
                Ok((url, Err(e))) if e.lost() => { seen.remove(&url); }
                _ => {}
            },
            // 時間到了，正在讀的讀完就好
            () = sleep_until(end), if !rx.is_closed() || !asking.is_empty() => {
                asking.shutdown().await;
                rx.close();
                while rx.try_recv().is_ok() {}
            }
            else => return found,
        }
    }
}

/// 網卡的位址與遮罩
type Card = (Ipv4Addr, Ipv4Addr);

/// 系統不讓我們送到區域網路；macOS 15 起沒有「區域網路」的權限時是這樣。
pub async fn barred() -> bool {
    let mut no = false;
    // 只看家裡的網路：VPN 與 Tailscale 那幾張不用權限也送得出去
    for card in cards(&[]).into_iter().filter(|c| c.0.is_private()) {
        let Ok(s) = socket(card.0) else { continue };
        match s.send_to(message(KINDS[2], GROUP, 1).as_bytes(), GROUP).await {
            Ok(_) => return false,
            Err(e) => no |= matches!(e.kind(), io::ErrorKind::HostUnreachable | io::ErrorKind::PermissionDenied),
        }
    }
    no
}

/// 要從哪些網卡送。本機自己的（127）只有在沒有別的時候才用
fn cards(from: &[Ipv4Addr]) -> Vec<Card> {
    let mut all: Vec<Card> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) if !a.ip.is_unspecified() => Some((a.ip, a.netmask)),
            _ => None,
        })
        .collect();
    if !from.is_empty() {
        // 問不到遮罩的，當成家裡最常見的那一種
        let mask = |ip: &Ipv4Addr| all.iter().find(|c| c.0 == *ip).map_or(Ipv4Addr::new(255, 255, 255, 0), |c| c.1);
        return from.iter().map(|ip| (*ip, mask(ip))).collect();
    }
    // 家裡的網路排前面，自動取的 169.254 最後
    all.sort_by_key(|(ip, _)| (ip.is_loopback(), ip.is_link_local(), !ip.is_private()));
    all.dedup();
    if all.first().is_some_and(|(ip, _)| !ip.is_loopback()) {
        all.retain(|(ip, _)| !ip.is_loopback());
    }
    all.truncate(CARDS);
    all
}

fn socket(card: Ipv4Addr) -> io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.bind(&SocketAddr::from((card, 0)).into())?;
    s.set_multicast_if_v4(&card)?;
    s.set_multicast_ttl_v4(4)?;
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

/// 從一張網卡問，把聽到的描述檔網址送出去。一直到放手為止
async fn ask(card: Card, to: Vec<SocketAddrV4>, wait: Duration, out: mpsc::UnboundedSender<(Url, Ipv4Addr, Card)>) {
    let Ok(s) = socket(card.0) else { return };
    let start = Instant::now();
    let mx = (wait.as_secs() / 2).clamp(1, 3);
    let mut rounds = ROUNDS.iter().map(|ms| start + Duration::from_millis(*ms)).filter(|t| *t < start + wait);
    let mut next = rounds.next();
    let mut buf = vec![0; 8192];
    loop {
        tokio::select! {
            () = sleep_until(next.unwrap_or(start)), if next.is_some() => {
                next = rounds.next();
                for to in &to {
                    for kind in KINDS {
                        // 這張網卡不能多播就算了，別張還在
                        let _ = s.send_to(message(kind, *to, mx).as_bytes(), to).await;
                    }
                }
            }
            got = s.recv_from(&mut buf) => match got {
                Ok((n, from)) => {
                    if let (Some(url), IpAddr::V4(ip)) = (location(&buf[..n]), from.ip()) {
                        if out.send((url, ip, card)).is_err() {
                            return;
                        }
                    }
                }
                // Windows 會把「那個埠沒有人聽」當成下一次接收的錯誤，繼續聽就好
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            },
        }
    }
}

fn message(kind: &str, to: SocketAddrV4, mx: u64) -> String {
    // 單播的不寫 MX（UPnP 1.1 的 1.3.2），但 1.0 的播放機要有才回，所以都寫
    format!("M-SEARCH * HTTP/1.1\r\nHOST: {to}\r\nMAN: \"ssdp:discover\"\r\nMX: {mx}\r\nST: {kind}\r\nUSER-AGENT: UPnP/1.1 Rondo\r\n\r\n")
}

/// 回答裡的描述檔網址
fn location(b: &[u8]) -> Option<Url> {
    let text = String::from_utf8_lossy(b);
    let mut lines = text.lines();
    let mut first = lines.next()?.split_whitespace();
    if !first.next()?.starts_with("HTTP/") || first.next()? != "200" {
        return None;
    }
    let mut at = lines.filter_map(|l| l.split_once(':')).filter(|(k, _)| k.trim().eq_ignore_ascii_case("location"));
    Url::parse(at.next()?.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers() {
        let b = b"HTTP/1.1 200 OK\r\nEXT:\r\nLocation:http://192.168.1.9:49152/a/description.xml\r\nST: x\r\n\r\n";
        assert_eq!(location(b).unwrap().to_string(), "http://192.168.1.9:49152/a/description.xml");
        assert!(location(b"NOTIFY * HTTP/1.1\r\nLOCATION: http://192.168.1.9/\r\n\r\n").is_none());
        assert!(location(b"HTTP/1.1 200 OK\r\nLOCATION: file:///etc/passwd\r\n\r\n").is_none());
        assert!(location(b"\xff\xfe").is_none());
        assert!(location(b"").is_none());
    }
}
