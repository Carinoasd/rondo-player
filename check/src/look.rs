//! 播放以外的查看：這台電腦、裝置描述的原文、音樂伺服器（L2）與它的網路資料夾。全部只讀。

use crate::text::T;
use crate::t;
use lumin::http::{self, Url};
use lumin::xml::{self, Node};
use lumin::{soap, Error, Service, Track};
use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::Instant;

// ---------- 這台電腦 ----------

/// 系統與版本，例如「macOS 15.5 aarch64」
pub fn system() -> String {
    let mut s = std::env::consts::OS.to_owned();
    if cfg!(target_os = "macos") {
        let v = Command::new("/usr/bin/sw_vers").arg("-productVersion").output();
        let v = v.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default();
        s = format!("macOS {v}");
    }
    format!("{s} {}", std::env::consts::ARCH)
}

fn run(program: &str, args: &[&str]) -> bool {
    Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok()
}

/// 用預設的瀏覽器開
pub fn browse(url: &str) -> bool {
    if cfg!(target_os = "macos") {
        run("/usr/bin/open", &[url])
    } else if cfg!(windows) {
        run("rundll32", &["url.dll,FileProtocolHandler", url])
    } else {
        run("xdg-open", &[url])
    }
}

/// 打開「隱私權與安全性」的區域網路那一頁
pub fn settings() {
    if cfg!(target_os = "macos") {
        run("/usr/bin/open", &["x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork"]);
    }
}

/// 做到一半不要讓 Mac 睡著；我們結束它就跟著結束
pub fn awake() {
    if cfg!(target_os = "macos") {
        run("/usr/bin/caffeinate", &["-i", "-w", &std::process::id().to_string()]);
    }
}

fn cards() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let all = if_addrs::get_if_addrs().unwrap_or_default().into_iter().filter(|i| !i.is_loopback());
    let mut all: Vec<_> = all
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) => Some((a.ip, a.netmask)),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect();
    all.sort();
    all.dedup();
    all
}

/// 兩個位址在同一段網路嗎；`None` 是看不出來
pub fn together(local: IpAddr, other: IpAddr) -> Option<bool> {
    let (IpAddr::V4(l), IpAddr::V4(o)) = (local, other) else { return None };
    let (ip, mask) = cards().into_iter().find(|c| c.0 == l)?;
    Some(u32::from(ip) & u32::from(mask) == u32::from(o) & u32::from(mask))
}

/// 找不到播放機時，問題像在哪裡
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// 沒有連上網路
    Offline,
    /// 系統不讓我們送：macOS 15 起沒有「區域網路」的權限時是這樣
    Blocked,
    /// 送得出去，就是沒有人回
    Silent,
}

impl Trouble {
    pub fn name(self) -> T {
        match self {
            Trouble::Offline => t!("電腦沒有連上網路", "this computer is offline"),
            Trouble::Blocked => t!("系統不讓這個工具連到家裡的網路", "the system blocks this tool from the local network"),
            Trouble::Silent => t!("送得出去，但沒有播放機回答", "messages go out, but no player answers"),
        }
    }
}

pub async fn trouble() -> Trouble {
    let all = cards();
    if all.is_empty() {
        return Trouble::Offline;
    }
    let mut blocked = false;
    for (ip, _) in all {
        let Ok(s) = socket(ip) else { continue };
        // 權限的視窗還沒按之前也會先被擋，所以多試幾次
        for _ in 0..3 {
            match s.send_to(b"M-SEARCH * HTTP/1.1\r\n\r\n", lumin::ssdp::GROUP).await {
                Ok(_) => return Trouble::Silent,
                Err(e) => blocked |= matches!(e.kind(), io::ErrorKind::HostUnreachable | io::ErrorKind::PermissionDenied),
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    if blocked { Trouble::Blocked } else { Trouble::Offline }
}

// ---------- 裝置描述的原文 ----------

/// 描述檔裡 [`lumin::Device`] 沒有留下來的
#[derive(Debug, Default)]
pub struct Paper {
    /// `Server:` 標頭：ohNet 的會寫自己是 ohNet
    pub server: String,
    pub about: String,
    pub number: String,
    /// 一定不能進報告的：序號、每個裝置的 UDN 與名字
    pub secret: Vec<String>,
    root: Node,
}

pub async fn paper(url: &Url) -> lumin::Result<Paper> {
    let r = http::get(url, Duration::from_secs(5), 512 * 1024).await?;
    let root = xml::parse(&r.body)?;
    let mut p = Paper { server: r.header("server").unwrap_or_default().to_owned(), ..Paper::default() };
    fn walk(n: &Node, f: &mut dyn FnMut(&Node)) {
        f(n);
        n.kids.iter().for_each(|k| walk(k, f));
    }
    walk(&root, &mut |n| {
        if ["UDN", "serialNumber", "friendlyName", "presentationURL", "URLBase", "UPC"].contains(&n.name.as_str()) {
            p.secret.push(n.text.trim().trim_start_matches("uuid:").to_owned());
        }
    });
    if let Some(d) = root.child("device") {
        p.about = d.get("modelDescription").to_owned();
        p.number = d.get("modelNumber").to_owned();
    }
    p.root = root;
    Ok(p)
}

// ---------- 音樂伺服器 ----------

#[derive(Debug, Clone)]
pub struct Server {
    pub name: String,
    pub maker: String,
    pub model: String,
    pub url: Url,
    pub secret: Vec<String>,
    content: Service,
}

impl Server {
    /// 像 LUMIN L2 嗎
    pub fn l2(&self) -> bool {
        [&self.maker, &self.model, &self.name].iter().any(|s| {
            let s = s.to_lowercase();
            s.contains("lumin") || s.contains("pixel magic") || s.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "l2")
        })
    }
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

/// 找 UPnP 的音樂伺服器，問四秒。`lumin` 的搜尋只留播放機，所以這裡另外問
pub async fn servers(s: &lumin::ssdp::Search) -> Vec<Server> {
    const KIND: &str = "urn:schemas-upnp-org:device:MediaServer:1";
    let ask = format!("M-SEARCH * HTTP/1.1\r\nHOST: {}\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {KIND}\r\nUSER-AGENT: UPnP/1.1 Rondo\r\n\r\n", s.to);
    let from = if s.from.is_empty() { cards().into_iter().map(|c| c.0).collect() } else { s.from.clone() };
    let mut asking = tokio::task::JoinSet::new();
    for card in from {
        let (ask, to, wait) = (ask.clone(), s.to, s.wait);
        asking.spawn(async move {
            let mut urls = HashSet::new();
            let Ok(s) = socket(card) else { return urls };
            let end = Instant::now() + wait;
            let mut buf = vec![0; 8192];
            for round in 0..3 {
                let _ = s.send_to(ask.as_bytes(), to).await;
                let till = if round == 2 { end } else { Instant::now() + wait / 5 };
                while let Ok(Ok((n, from))) = tokio::time::timeout_at(till, s.recv_from(&mut buf)).await {
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let at = text.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case("location"));
                    // 只到回答的那一台拿
                    if let Some(u) = at.and_then(|(_, u)| Url::parse(u)).filter(|u| u.ip().map(IpAddr::V4) == Some(from.ip())) {
                        urls.insert(u);
                    }
                }
            }
            urls
        });
    }
    let mut urls = HashSet::new();
    while let Some(Ok(u)) = asking.join_next().await {
        urls.extend(u);
    }
    let mut all: Vec<Server> = Vec::new();
    for url in urls.into_iter().take(32) {
        if let Some(s) = server(&url).await {
            if !all.iter().any(|a| a.secret == s.secret) {
                all.push(s);
            }
        }
    }
    all.sort_by_key(|s| (!s.l2(), s.name.clone()));
    all
}

/// 讀一台的描述檔；沒有 ContentDirectory 的不要
pub async fn server(url: &Url) -> Option<Server> {
    let p = paper(url).await.ok()?;
    let mut found = None;
    fn hunt<'a>(d: &'a Node, found: &mut Option<(&'a Node, &'a Node)>) {
        for s in d.children("serviceList").flat_map(|l| l.children("service")) {
            if found.is_none() && s.get("serviceType").contains(":service:ContentDirectory:") {
                *found = Some((d, s));
            }
        }
        for k in d.children("deviceList").flat_map(|l| l.children("device")) {
            hunt(k, found);
        }
    }
    let top = p.root.child("device")?;
    hunt(top, &mut found);
    let (d, s) = found?;
    let base = p.root.child("URLBase").and_then(|b| url.join(&b.text)).unwrap_or_else(|| url.clone());
    let mut control = base.join(s.get("controlURL"))?;
    // 只和給描述檔的那一台說話
    control.host = url.host.clone();
    let content = Service { kind: s.get("serviceType").to_owned(), control };
    let own = |k: &str| d.get(k).to_owned();
    Some(Server { name: own("friendlyName"), maker: own("manufacturer"), model: own("modelName"), url: url.clone(), secret: p.secret, content })
}

/// 從最上層一路往下，找到第一個放著歌的資料夾，拿裡面的頭兩首。最多問 60 次
pub async fn songs(s: &Server) -> lumin::Result<Vec<Track>> {
    let mut open = vec!["0".to_owned()];
    let mut seen = HashSet::new();
    let mut last = None;
    for _ in 0..60 {
        let Some(id) = open.pop() else { break };
        if !seen.insert(id.clone()) {
            continue;
        }
        let args = [
            ("ObjectID", id.as_str()),
            ("BrowseFlag", "BrowseDirectChildren"),
            ("Filter", "*"),
            ("StartingIndex", "0"),
            ("RequestedCount", "30"),
            ("SortCriteria", ""),
        ];
        let a = match soap::call(&s.content, "Browse", &args, Duration::from_secs(8)).await {
            Ok(a) => a,
            Err(e) if e.lost() => return Err(e),
            Err(e) => {
                last = Some(e);
                continue;
            }
        };
        let root = xml::parse_str(a.text("Result")?.trim())?;
        let here: Vec<Track> = root.children("item").filter_map(song).filter(|t| near(&t.url, &s.url)).take(2).collect();
        if !here.is_empty() {
            return Ok(here);
        }
        // 後面放進去的先看，所以反過來：先走每一層的第一個
        let kids: Vec<String> = root.children("container").filter_map(|c| c.attr("id")).map(str::to_owned).collect();
        open.extend(kids.into_iter().rev());
    }
    last.map_or(Ok(Vec::new()), Err)
}

fn song(n: &Node) -> Option<Track> {
    let r = n.children("res").find(|r| r.attr("protocolInfo").is_some_and(|p| p.starts_with("http-get:") && p.contains(":audio/")))?;
    let num = |k: &str| r.attr(k).and_then(|v| v.trim().parse::<u32>().ok());
    // 只留播放要用的；歌名、演出者都不拿
    Some(Track {
        url: r.text.trim().to_owned(),
        mime: r.attr("protocolInfo")?.split(':').nth(2)?.to_owned(),
        rate: num("sampleFrequency"),
        bits: num("bitsPerSample"),
        channels: num("nrAudioChannels"),
        size: r.attr("size").and_then(|v| v.parse().ok()),
        ..Track::default()
    })
}

/// 歌的網址就在那一台上
fn near(url: &str, server: &Url) -> bool {
    Url::parse(url).is_some_and(|u| u.host == server.host)
}

/// 向音樂伺服器只要一個位元組，看它給不給中間的一段：狀態、格式、整份多大
pub async fn peek(url: &str) -> lumin::Result<(u16, String, bool)> {
    let url = Url::parse(url).ok_or(Error::Bad("網址"))?;
    let r = http::ask("GET", &url, &[("Range", "bytes=1-1")], b"", Duration::from_secs(5), 64 * 1024).await?;
    Ok((r.status, r.header("content-type").unwrap_or_default().to_owned(), r.header("content-range").is_some()))
}

// ---------- 網路資料夾 ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Smb {
    /// 埠沒開
    Closed,
    /// 會說新的（SMB 2 或 3），後面是版本代號，例如 0x0311
    New(u16),
    /// 埠開著，但不會說新的：只有舊的 SMB 1，新的 Windows 預設連不到
    Old,
}

/// 只問「你會說哪一版」，不登入，不看有什麼資料夾
pub async fn smb(ip: IpAddr, port: u16) -> Smb {
    let wait = Duration::from_secs(4);
    let Ok(Ok(mut c)) = tokio::time::timeout(wait, TcpStream::connect((ip, port))).await else { return Smb::Closed };
    let talk = async {
        c.write_all(&hello()).await.ok()?;
        let mut b = [0; 4 + 64 + 6];
        c.read_exact(&mut b).await.ok()?;
        (b[4..8] == *b"\xfeSMB").then(|| u16::from_le_bytes([b[72], b[73]]))
    };
    match tokio::time::timeout(wait, talk).await {
        Ok(Some(v)) => Smb::New(v),
        _ => Smb::Old,
    }
}

/// SMB2 NEGOTIATE（MS-SMB2 2.2.3），只問到 3.0.2，不必帶加密的選項
fn hello() -> Vec<u8> {
    let mut b = vec![0u8; 4];
    b.extend(b"\xfeSMB");
    b.extend(64u16.to_le_bytes());
    // 信用、狀態、指令 0、要一份信用，其餘是 0
    b.extend([0; 8]);
    b.extend(1u16.to_le_bytes());
    b.resize(4 + 64, 0);
    let versions = [0x0202u16, 0x0210, 0x0300, 0x0302];
    b.extend(36u16.to_le_bytes());
    b.extend((versions.len() as u16).to_le_bytes());
    // 可以簽章；保留、能力
    b.extend(1u16.to_le_bytes());
    b.extend([0; 6]);
    // 每次不同的編號，再來是 0 的開始時間
    b.extend(std::iter::repeat_with(|| fastrand::u8(..)).take(16));
    b.extend([0; 8]);
    versions.iter().for_each(|v| b.extend(v.to_le_bytes()));
    let n = b.len() as u32 - 4;
    b[..4].copy_from_slice(&n.to_be_bytes());
    b
}
