//! 對外連線的唯一出口：只連白名單上的 HTTPS 網域，限制大小與頻率，遇到忙線就退避。
use crate::db::lock;
use axum::http::Uri;
use serde_json::Value;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// 只有程式名稱與版本，不含任何使用者或儲存庫的資訊。
pub const AGENT: &str = concat!("Rondo/", env!("CARGO_PKG_VERSION"));
/// Bangumi 不要只有「名稱/版本」的寫法，所以多寫用途。它也建議附上開發者的帳號與網址；那是個人的資訊，不寫。
pub const BANGUMI_AGENT: &str = concat!("Rondo/", env!("CARGO_PKG_VERSION"), " (personal desktop music player)");

pub struct Request<'a> {
    pub url: &'a str,
    /// 有內容時以 JSON 送出
    pub body: Option<String>,
    /// 回應的大小上限（解壓縮之後）
    pub limit: u64,
    /// 等的時候已經被關掉，就不必再送
    pub off: &'a dyn Fn() -> bool,
}

pub struct Reply {
    pub status: u16,
    pub location: Option<String>,
    pub retry_after: Option<u64>,
    /// 對方整體太忙，不是我們送太快
    pub crowded: bool,
    pub body: Vec<u8>,
}

/// 送出一次要求，不跟隨轉址。測試時換成錄好的回應。
pub trait Web: Send + Sync {
    fn send(&self, r: &Request) -> Result<Reply, String>;

    /// 下載大檔案，收到一段就交給 `put`，它說不要就停；等資料的時候也會拿空的去問它。回覆的 `body` 是空的，一樣不跟隨轉址。
    fn pull(&self, url: &str, put: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<Reply, String> {
        let r = self.send(&Request { url, body: None, limit: u64::MAX - 1, off: &|| false })?;
        if r.status == 200 {
            put(&r.body)?;
        }
        Ok(Reply { body: Vec::new(), ..r })
    }
}

/// 完全不連線。
pub struct Nowhere;

impl Web for Nowhere {
    fn send(&self, _: &Request) -> Result<Reply, String> {
        Err("離線".into())
    }
}

pub struct Https(ureq::Agent);

impl Https {
    pub fn new() -> Self {
        let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
        let config = ureq::Agent::config_builder().https_only(true).max_redirects(0).max_redirects_will_error(false).http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(40))).timeout_connect(Some(Duration::from_secs(10))).user_agent(AGENT).tls_config(tls).build();
        Self(config.new_agent())
    }

    fn get(&self, url: &str) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        self.0.get(url).header("User-Agent", agent_of(url))
    }

    fn post(&self, url: &str) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        self.0.post(url).header("User-Agent", agent_of(url)).header("Content-Type", "application/json").header("Accept", "application/json")
    }
}

fn agent_of(url: &str) -> &'static str {
    if url.starts_with("https://api.bgm.tv/") || url.starts_with("https://lain.bgm.tv/") { BANGUMI_AGENT } else { AGENT }
}

impl Default for Https {
    fn default() -> Self {
        Self::new()
    }
}

/// MusicBrainz 整體或搜尋忙線時會隨機退回一部分要求；自己送太快時說的是「exceeding the allowable rate limit」。
fn shed(who: &str, body: &[u8]) -> bool {
    who == "global" || who.ends_with("-shed") || String::from_utf8_lossy(body).contains("server is currently busy")
}

/// 把內容一段一段交給 `put`。讀在另一條執行緒做：連線斷了卻沒有通知時（休眠、換網路）會卡在讀，這樣還是可以取消，太久沒有資料也會停。
pub fn flow(mut from: impl Read + Send + 'static, most: Duration, put: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
    let (send, got) = std::sync::mpsc::sync_channel(4);
    std::thread::spawn(move || loop {
        let mut part = vec![0; 1 << 18];
        let r = from.read(&mut part).map(|n| { part.truncate(n); part }).map_err(|e| e.to_string());
        let end = r.as_ref().map_or(true, Vec::is_empty);
        if send.send(r).is_err() || end {
            return;
        }
    });
    let mut last = Instant::now();
    loop {
        match got.recv_timeout(Duration::from_millis(250)) {
            Ok(r) => {
                let part = r?;
                if part.is_empty() {
                    return Ok(());
                }
                last = Instant::now();
                put(&part)?;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if last.elapsed() < most => put(&[])?,
            Err(_) => return Err("對方一直沒有回應".into()),
        }
    }
}

impl Web for Https {
    fn send(&self, r: &Request) -> Result<Reply, String> {
        let go = || match &r.body {
            Some(b) => self.post(r.url).send(b),
            None => self.get(r.url).call(),
        };
        let again = || { std::thread::sleep(Duration::from_millis(1100)); !(r.off)() };
        // 重複使用的連線可能剛好被對方關掉，換新的再試一次；隔一下，不超過每秒一次
        let mut got = go().or_else(|e| if matches!(e, ureq::Error::Io(_)) && again() { go() } else { Err(e) }).map_err(|e| e.to_string())?;
        let head = |k: &str| got.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
        let who = head("x-ratelimit-who").unwrap_or_default();
        let (location, retry_after) = (head("location"), head("retry-after").and_then(|v| v.trim().parse().ok()));
        let mut body = Vec::new();
        got.body_mut().as_reader().take(r.limit + 1).read_to_end(&mut body).map_err(|e| e.to_string())?;
        let status = got.status().as_u16();
        Ok(Reply { status, location, retry_after, crowded: status == 503 && shed(&who, &body), body })
    }

    fn pull(&self, url: &str, put: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<Reply, String> {
        // 幾百 MB 可能要好幾分鐘，所以不限全部的時間，只限連線；多久沒有資料由 `flow` 看
        let got = self.get(url).config().timeout_global(None).timeout_recv_response(Some(Duration::from_secs(40))).timeout_recv_body(Some(Duration::from_secs(3 * 3600))).build().call().map_err(|e| e.to_string())?;
        let status = got.status().as_u16();
        let location = got.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
        if status == 200 {
            flow(got.into_body().into_reader(), Duration::from_secs(60), put)?;
        }
        Ok(Reply { status, location, retry_after: None, crowded: false, body: Vec::new() })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Fail {
    /// 連不上；不是這一筆資料的問題
    Offline(String),
    /// 試了幾次，對方都忙線
    Busy,
    /// 對方忙線中，還要等這麼久；這次沒有送出
    Hold(Duration),
    /// 沒有這筆資料
    Missing,
    /// 回應不能用
    Bad(String),
    /// 程式要結束或功能被關掉
    Stopped,
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Fail::Offline(e) => write!(f, "連不上：{e}"),
            Fail::Busy | Fail::Hold(_) => f.write_str("對方忙線"),
            Fail::Missing => f.write_str("沒有資料"),
            Fail::Bad(e) => write!(f, "回應不能用：{e}"),
            Fail::Stopped => f.write_str("已停止"),
        }
    }
}

struct Site {
    hosts: &'static [&'static str],
    /// 一次補充一個額度的時間，以及最多累積幾個
    every: Duration,
    burst: u32,
}

const fn site(hosts: &'static [&'static str], ms: u64, burst: u32) -> Site {
    Site { hosts, every: Duration::from_millis(ms), burst }
}

/// 可以連的網域與頻率，同一組共用額度。沒有附聯絡方式的程式，Wikimedia 每分鐘只給 10 次。
/// Bangumi 沒有寫明上限；它公開的程式裡是十分鐘 3000 次，超過就擋一小時，這裡只用五分之一。
const SITES: [Site; 9] = [
    site(&["musicbrainz.org"], 1100, 1),
    site(&["coverartarchive.org", "archive.org", ".archive.org"], 1000, 3),
    site(&["www.wikidata.org", "zh.wikipedia.org", "ja.wikipedia.org", "en.wikipedia.org", "commons.wikimedia.org"], 7500, 2),
    site(&["upload.wikimedia.org", "thumb.wikimedia.org"], 1000, 2),
    site(&["lrclib.net"], 700, 2),
    site(&["graphql.anilist.co"], 2200, 2),
    site(&["query.wikidata.org"], 5000, 1),
    site(&["api.bgm.tv"], 1100, 1),
    site(&["lain.bgm.tv"], 1100, 2),
];

/// 網址屬於哪一組；不在白名單、不是 HTTPS、帶有帳號或連接埠的一律拒絕。
fn site_of(url: &str) -> Option<usize> {
    let u: Uri = url.parse().ok()?;
    let host = u.host()?.to_ascii_lowercase();
    if u.scheme_str() != Some("https") || !u.authority()?.as_str().eq_ignore_ascii_case(&host) {
        return None;
    }
    SITES.iter().position(|s| s.hosts.iter().any(|h| if h.starts_with('.') { host.ends_with(h) } else { host == *h }))
}

/// 可以在瀏覽器打開的來源頁面。
pub fn is_source_page(url: &str) -> bool {
    let host = url.parse::<Uri>().ok().and_then(|u| u.host().map(str::to_ascii_lowercase));
    let plain = |h: &str| ["creativecommons.org", "anilist.co", "bgm.tv", "www.gnu.org", "wikimedia.org", "www.wikipedia.org"].contains(&h);
    site_of(url).is_some() || url == super::offline::PAGE || (url.starts_with("https://") && host.is_some_and(|h| plain(&h)))
}

struct Gate {
    /// 使用者單獨關掉的來源
    shut: bool,
    tokens: f64,
    at: Instant,
    hold: Option<Instant>,
    fails: u32,
    crowded: u32,
}

pub struct Net {
    web: Arc<dyn Web>,
    gates: Mutex<Vec<Gate>>,
    stop: AtomicBool,
    wake: Condvar,
    /// 測試時不必真的等
    pace: f64,
}

impl Net {
    pub fn new(web: Arc<dyn Web>, pace: f64) -> Self {
        let gates = SITES.iter().map(|s| Gate { shut: false, tokens: s.burst as f64, at: Instant::now(), hold: None, fails: 0, crowded: 0 }).collect();
        Self { web, gates: Mutex::new(gates), stop: AtomicBool::new(false), wake: Condvar::new(), pace }
    }

    /// 停止或恢復；停止時正在等待的都會立刻放棄。
    pub fn stop(&self, on: bool) {
        self.stop.store(on, Ordering::SeqCst);
        drop(lock(&self.gates));
        self.wake.notify_all();
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// 只停止或恢復一個來源；`host` 是網域的結尾。
    pub fn shut(&self, host: &str, on: bool) {
        lock(&self.gates).iter_mut().zip(&SITES).filter(|x| x.1.hosts[0].ends_with(host)).for_each(|x| x.0.shut = on);
        self.wake.notify_all();
    }

    fn off(&self, i: usize) -> bool {
        self.stopped() || lock(&self.gates)[i].shut
    }

    /// 等到輪到自己。需要等很久（對方忙線）時直接回報，讓別的工作先做。
    fn wait(&self, i: usize) -> Result<(), Fail> {
        let s = &SITES[i];
        let every = s.every.as_secs_f64() * self.pace;
        let mut gates = lock(&self.gates);
        loop {
            let g = &mut gates[i];
            if self.stopped() || g.shut {
                return Err(Fail::Stopped);
            }
            let now = Instant::now();
            if let Some(until) = g.hold {
                if until > now {
                    if until - now > Duration::from_secs(30) {
                        return Err(Fail::Hold(until - now));
                    }
                    gates = self.wake.wait_timeout(gates, until - now).unwrap_or_else(|e| e.into_inner()).0;
                    continue;
                }
                g.hold = None;
            }
            if every > 0.0 {
                g.tokens = (g.tokens + (now - g.at).as_secs_f64() / every).min(s.burst as f64);
            }
            g.at = now;
            if every == 0.0 || g.tokens >= 1.0 {
                g.tokens -= if every > 0.0 { 1.0 } else { 0.0 };
                return Ok(());
            }
            let need = Duration::from_secs_f64((1.0 - g.tokens) * every);
            gates = self.wake.wait_timeout(gates, need).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn settle(&self, i: usize, r: &Reply) {
        let mut gates = lock(&self.gates);
        let g = &mut gates[i];
        if r.status != 429 && r.status < 500 {
            (g.fails, g.crowded) = (0, 0);
            return;
        }
        let asked = r.retry_after.unwrap_or(0).min(3600) as f64;
        let back = if r.crowded {
            g.crowded += 1;
            crowded_wait(g.crowded).max(asked)
        } else {
            g.fails += 1;
            // 5、10、20 秒……最多十分鐘；對方有指定時間時至少等那麼久
            ((5u64 << (g.fails - 1).min(7)).min(600) as f64).max(asked)
        };
        g.hold = Some(Instant::now() + Duration::from_secs_f64(back * self.pace));
    }

    pub fn fetch(&self, url: &str, body: Option<String>, limit: u64) -> Result<Vec<u8>, Fail> {
        let mut url = url.to_string();
        let (mut tries, mut crowded, mut hops) = (0, 0, 0);
        loop {
            let i = site_of(&url).ok_or_else(|| Fail::Bad("不在白名單的網址".into()))?;
            self.wait(i)?;
            let r = self.web.send(&Request { url: &url, body: body.clone(), limit, off: &|| self.off(i) }).map_err(Fail::Offline)?;
            if self.off(i) {
                return Err(Fail::Stopped);
            }
            match r.status {
                200 if r.body.len() as u64 > limit => return Err(Fail::Bad("回應太大".into())),
                200 => {
                    self.settle(i, &r);
                    return Ok(r.body);
                }
                301 | 302 | 303 | 307 | 308 if body.is_none() && hops < 5 => {
                    self.settle(i, &r);
                    // 只接受完整網址；CAA 給的是 http，一律改用 https
                    let to = r.location.unwrap_or_default();
                    url = to.strip_prefix("http://").map_or(to.clone(), |x| format!("https://{x}"));
                    hops += 1;
                }
                400 | 404 | 410 => {
                    self.settle(i, &r);
                    return Err(Fail::Missing);
                }
                // 剛好被退回，不是這筆資料的問題；多試幾次，還是不行就讓別的先做
                503 if r.crowded => {
                    self.settle(i, &r);
                    crowded += 1;
                    if crowded >= 12 {
                        return Err(Fail::Hold(Duration::from_secs_f64(crowded_wait(crowded) * self.pace)));
                    }
                }
                429 | 500..=599 => {
                    self.settle(i, &r);
                    tries += 1;
                    if tries >= 3 {
                        crate::log(&format!("外部網站 {} 連續回覆 {}", SITES[i].hosts[0], r.status));
                        return Err(Fail::Busy);
                    }
                }
                n => return Err(Fail::Bad(format!("HTTP {n}"))),
            }
        }
    }

    /// 下載大檔案用；呼叫的人自己看網址。
    pub(crate) fn web(&self) -> &dyn Web {
        &*self.web
    }

    pub fn json(&self, url: &str) -> Result<Value, Fail> {
        parse(&self.fetch(url, None, 12 << 20)?)
    }

    pub fn post(&self, url: &str, body: &Value) -> Result<Value, Fail> {
        parse(&self.fetch(url, Some(body.to_string()), 4 << 20)?)
    }
}

/// 整體忙線時等多久再試：每次被退回的機會差不多，所以先短後長，最多三十秒，並加上隨機，免得大家同時再來。
fn crowded_wait(n: u32) -> f64 {
    let base = if n <= 8 { 3.0 } else { (3.0 * f64::from(1u32 << (n - 8).min(3))).min(20.0) };
    base * (1.0 + fastrand::f64() * 0.5)
}

fn parse(b: &[u8]) -> Result<Value, Fail> {
    serde_json::from_slice(b).map_err(|e| Fail::Bad(e.to_string()))
}

/// 放進網址參數的文字。
pub fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_hosts_over_https() {
        for u in ["https://musicbrainz.org/ws/2/", "https://dn721308.ca.archive.org/0/x.jpg", "https://ARCHIVE.org/x", "https://api.bgm.tv/v0/search/subjects?limit=20"] {
            assert!(site_of(u).is_some(), "{u}");
        }
        for u in ["http://musicbrainz.org/", "https://musicbrainz.org.evil.example/", "https://evil.example/", "https://a@musicbrainz.org/", "https://evilarchive.org/",
                  "https://musicbrainz.org:8443/", "https://bgm.tv/", "https://127.0.0.1/", "file:///etc/passwd", "//musicbrainz.org/", "/x", ""] {
            assert!(site_of(u).is_none(), "{u}");
        }
        assert!(is_source_page("https://creativecommons.org/licenses/by-sa/4.0/") && is_source_page("https://bgm.tv/subject/1") && !is_source_page("https://evil.example/") && !is_source_page("javascript:alert(1)"));
    }

    type Script = Mutex<Vec<(u16, Option<&'static str>, Option<u64>, usize)>>;

    /// 依序回覆，並記下要求了哪些網址。
    struct Fake(Script, Mutex<Vec<String>>);
    impl Web for Fake {
        fn send(&self, r: &Request) -> Result<Reply, String> {
            lock(&self.1).push(r.url.into());
            let (status, to, retry_after, n) = lock(&self.0).remove(0);
            Ok(Reply { status: if status == 999 { 503 } else { status }, location: to.map(str::to_string), retry_after, crowded: status == 999, body: vec![b'1'; n] })
        }
    }

    fn run(list: Vec<(u16, Option<&'static str>, Option<u64>, usize)>) -> (Result<Vec<u8>, Fail>, Vec<String>) {
        let f = Arc::new(Fake(Mutex::new(list), Mutex::default()));
        let r = Net::new(f.clone(), 0.0).fetch("https://coverartarchive.org/a", None, 10);
        let seen = lock(&f.1).clone();
        (r, seen)
    }

    #[test]
    fn redirects_retries_and_limits() {
        assert_eq!(run(vec![(307, Some("http://archive.org/b"), None, 0), (200, None, None, 3)]), (Ok(b"111".to_vec()), vec!["https://coverartarchive.org/a".into(), "https://archive.org/b".into()]));
        // 被轉到白名單以外的地方：不連
        let (r, seen) = run(vec![(302, Some("https://127.0.0.1/x"), None, 0)]);
        assert!(matches!(r, Err(Fail::Bad(_))) && seen.len() == 1);
        assert!(matches!(run(vec![(200, None, None, 11)]).0, Err(Fail::Bad(_))));
        assert_eq!(run(vec![(404, None, None, 0)]).0, Err(Fail::Missing));
        assert_eq!(run(vec![(503, None, None, 0), (429, None, Some(9), 0), (200, None, None, 1)]).0, Ok(b"1".to_vec()));
        let (r, seen) = run(vec![(503, None, None, 0); 5]);
        assert!(r == Err(Fail::Busy) && seen.len() == 3);
        assert!(matches!(run(vec![(302, Some("https://archive.org/a"), None, 0); 9]).0, Err(Fail::Bad(_))));
    }

    /// 對方整體忙線（這裡用 999 代表）：短短等一下就再試，不會越等越久。
    #[test]
    fn crowded_is_not_our_fault() {
        let mut list = vec![(999, None, Some(1), 0); 11];
        list.push((200, None, None, 1));
        let (r, seen) = run(list);
        assert!(r.is_ok() && seen.len() == 12);
        assert!(matches!(run(vec![(999, None, None, 0); 20]), (Err(Fail::Hold(_)), seen) if seen.len() == 12));
        let busy = br#"{"error": "The MusicBrainz web server is currently busy. Please try again later."}"#;
        assert!(shed("global", b"") && shed("search-shed", b"") && shed("", busy));
        assert!(!shed("ip", b"Your requests are exceeding the allowable rate limit.") && !shed("", b""));
        for n in 1..60 {
            let w = crowded_wait(n);
            assert!((3.0..=30.0).contains(&w), "{n} {w}");
        }
        let net = Net::new(Arc::new(Nowhere), 1.0);
        let left = |i: usize| lock(&net.gates)[i].hold.unwrap() - Instant::now();
        let say = |crowded, retry_after| net.settle(0, &Reply { status: 503, location: None, retry_after, crowded, body: vec![] });
        (0..50).for_each(|_| say(true, Some(1)));
        assert!(left(0) <= Duration::from_secs(30));
        say(true, Some(90)); // 對方指定的時間仍要遵守
        assert!(left(0) > Duration::from_secs(85));
        (0..9).for_each(|_| say(false, None)); // 真的送太快或網站壞了：照舊越等越久
        assert!(left(0) > Duration::from_secs(500));
    }

    #[test]
    fn keeps_the_rate_and_stops_at_once() {
        let f = Arc::new(Fake(Mutex::new(vec![(200, None, None, 1); 9]), Mutex::default()));
        let net = Arc::new(Net::new(f, 0.1)); // 每 0.11 秒一次
        let t = Instant::now();
        for _ in 0..4 {
            net.fetch("https://musicbrainz.org/x", None, 10).unwrap();
        }
        assert!(t.elapsed() >= Duration::from_millis(320), "{:?}", t.elapsed());
        // 對方要求等很久：直接回報忙線，不卡住
        net.settle(0, &Reply { status: 503, location: None, retry_after: Some(3000), crowded: true, body: vec![] });
        assert!(matches!(net.fetch("https://musicbrainz.org/x", None, 10), Err(Fail::Hold(_))));
        net.stop(true);
        assert_eq!(net.fetch("https://lrclib.net/x", None, 10), Err(Fail::Stopped));
    }

    /// Bangumi 的要求帶自己的標頭（沒有個人資訊），不超過每秒一次。
    #[test]
    fn bangumi_is_asked_politely() {
        let web = Https::new();
        for (url, want) in [("https://api.bgm.tv/v0/persons/1", BANGUMI_AGENT), ("https://lain.bgm.tv/pic/1.jpg", BANGUMI_AGENT), ("https://musicbrainz.org/ws/2/", AGENT)] {
            assert!(web.get(url).headers_ref().unwrap()["user-agent"] == want && web.post(url).headers_ref().unwrap()["user-agent"] == want, "{url}");
        }
        assert!(AGENT != BANGUMI_AGENT && !BANGUMI_AGENT.contains('@') && !BANGUMI_AGENT.contains("//"));
        for (url, least) in [("https://api.bgm.tv/v0/x", 320), ("https://lain.bgm.tv/x", 210)] {
            let (net, t) = (Net::new(Arc::new(Fake(Mutex::new(vec![(200, None, None, 1); 4]), Mutex::default())), 0.1), Instant::now());
            (0..4).for_each(|_| drop(net.fetch(url, None, 10).unwrap()));
            assert!(t.elapsed() >= Duration::from_millis(least), "{url} {:?}", t.elapsed());
        }
    }

    /// 只關一個來源：排隊等著的立刻放棄，已經送出的回來也不要，別的來源照常。
    #[test]
    fn one_source_can_be_shut() {
        let f = Arc::new(Fake(Mutex::new(vec![(429, None, Some(20), 0), (200, None, None, 1)]), Mutex::default()));
        let net = Arc::new(Net::new(f.clone(), 1.0));
        let (n, t) = (net.clone(), Instant::now());
        let waiting = std::thread::spawn(move || n.fetch("https://api.bgm.tv/v0/x", None, 10));
        while lock(&net.gates)[7].hold.is_none() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        net.shut("bgm.tv", true);
        assert_eq!(waiting.join().unwrap(), Err(Fail::Stopped));
        assert!(t.elapsed() < Duration::from_secs(5) && lock(&f.1).len() == 1);
        assert_eq!(net.fetch("https://lain.bgm.tv/x", None, 10), Err(Fail::Stopped));
        assert!(net.fetch("https://lrclib.net/x", None, 10).is_ok() && lock(&f.1).len() == 2);
        /// 送出之後才被關掉。
        struct Late(std::sync::OnceLock<Arc<Net>>);
        impl Web for Late {
            fn send(&self, r: &Request) -> Result<Reply, String> {
                self.0.get().unwrap().shut("bgm.tv", true);
                assert!((r.off)(), "還在等的重試也不必送了");
                Ok(Reply { status: 200, location: None, retry_after: None, crowded: false, body: vec![b'1'] })
            }
        }
        let late = Arc::new(Late(Default::default()));
        let net = Arc::new(Net::new(late.clone(), 0.0));
        let _ = late.0.set(net.clone());
        assert_eq!(net.fetch("https://api.bgm.tv/v0/x", None, 10), Err(Fail::Stopped));
        net.shut("bgm.tv", false);
        assert!(!net.off(7));
    }
}
