//! 播放的部分：清單、時間往前走、拿音檔、預抓下一首。

use super::{Asleep, Config, Faults, Halt, Like};
use crate::fake::web::lock;
use crate::http::{header, Url};
use crate::{Details, Track, Transport};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpSocket;

/// 清單裡的一首
#[derive(Debug, Clone)]
pub(super) struct Item {
    pub id: u32,
    pub uri: String,
    pub didl: String,
    pub track: Track,
}

/// 去拿過一次檔案
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fetch {
    pub uri: String,
    /// 送出去的 Range；第一次一律是 `bytes=0-`
    pub range: String,
    /// 0 是連不上
    pub status: u16,
    pub content_type: String,
    /// 從第幾個位元組開始
    pub from: u64,
    pub body: Vec<u8>,
    /// 整份多大，伺服器說的
    pub total: Option<u64>,
    /// 這一次拿到結尾了
    pub done: bool,
}

/// 播過的一首
#[derive(Debug, Clone, PartialEq)]
pub struct Played {
    pub id: u32,
    pub uri: String,
    /// 停在、換掉在第幾秒
    pub seconds: f64,
    /// 播到結尾
    pub ended: bool,
}

/// 正在拿的一首。拿檔的工作往裡面寫，時間往前走的那邊讀
#[derive(Default)]
struct Got {
    from: u64,
    n: u64,
    total: Option<u64>,
    done: bool,
    failed: bool,
    head: Vec<u8>,
    /// 播到第幾個位元組
    used: u64,
    /// `State::fetches` 裡的哪一筆，正在寫
    log: Fetch,
}

struct Load {
    id: u32,
    got: Arc<Mutex<Got>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Load {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 問狀態時看到的
#[derive(Debug, Clone, Default)]
pub(super) struct View {
    pub transport: Transport,
    pub id: Option<u32>,
    pub pos: f64,
    /// 讀到檔頭才知道，之前是 0
    pub length: f64,
    pub tracks: u32,
    pub ids: Vec<u32>,
    pub token: u32,
    pub repeat: bool,
    pub shuffle: bool,
}

#[derive(Default)]
pub(super) struct Deck {
    pub like: Like,
    pub items: Vec<Item>,
    pub last_id: u32,
    /// 清單每變一次加一
    pub token: u32,
    pub transport: Transport,
    pub current: Option<u32>,
    pub pos: f64,
    pub tracks: u32,
    pub repeat: bool,
    pub shuffle: bool,
    pub played: Vec<Played>,
    old: Vec<Fetch>,
    load: Option<Load>,
    ahead: Option<Load>,
    /// 這一首的格式，讀過檔頭就留著（跳到中間重拿時沒有檔頭）
    form: Option<(u32, Details, f64)>,
    pick: Option<(u32, u32, Option<u32>)>,
}

impl Deck {
    pub fn new(like: Like) -> Deck {
        Deck { like, ..Deck::default() }
    }

    pub fn at(&self, id: u32) -> Option<usize> {
        self.items.iter().position(|i| i.id == id)
    }

    pub fn insert(&mut self, after: u32, uri: &str, didl: &str) -> Option<u32> {
        let at = match self.at(after) {
            Some(i) => i + 1,
            None if after == 0 => 0,
            // upmpdcli 找不到就放最後
            None if self.like == Like::Upmpdcli => self.items.len(),
            None => return None,
        };
        self.last_id += 1;
        self.token += 1;
        let track = Track::read(didl).unwrap_or_default();
        if self.like == Like::OpenHome && self.items.is_empty() {
            self.current = Some(self.last_id);
        }
        self.items.insert(at, Item { id: self.last_id, uri: uri.into(), didl: didl.into(), track });
        Some(self.last_id)
    }

    /// 拿掉正在播的那首：upmpdcli 就停了，OpenHome 自己的接著播下一首
    pub fn delete(&mut self, id: u32) -> bool {
        let Some(i) = self.at(id) else { return false };
        let on = self.current == Some(id);
        let was = self.transport;
        if on {
            self.leave(false);
        }
        self.items.remove(i);
        self.token += 1;
        if on {
            let next = self.items.get(i).map(|n| n.id).filter(|_| self.like == Like::OpenHome);
            match next {
                Some(n) if was == Transport::Playing || was == Transport::Buffering => self.enter(n),
                Some(n) => {
                    self.halt(Halt::Blank);
                    self.current = Some(n);
                }
                None => self.halt(Halt::Blank),
            }
        }
        true
    }

    pub fn clear(&mut self) {
        self.leave(false);
        self.items.clear();
        self.token += 1;
        self.halt(Halt::Blank);
    }

    /// 重開：什麼都沒了，只留給測試看的紀錄
    pub fn reset(&mut self) {
        self.leave(false);
        self.halt(Halt::Blank);
        *self = Deck { played: std::mem::take(&mut self.played), old: std::mem::take(&mut self.old), like: self.like, ..Deck::default() };
    }

    pub fn play(&mut self) {
        match self.transport {
            Transport::Paused => self.transport = Transport::Buffering,
            Transport::Stopped => {
                let id = self.current.filter(|id| self.at(*id).is_some()).or(self.items.first().map(|i| i.id));
                if let Some(id) = id {
                    self.start(id);
                }
            }
            // OpenHome 自己的：已經在播又叫它播，會從頭來
            _ if self.like == Like::OpenHome => {
                if let Some(id) = self.current {
                    self.start(id);
                }
            }
            _ => {}
        }
    }

    pub fn pause(&mut self) {
        if matches!(self.transport, Transport::Playing | Transport::Buffering) {
            self.transport = Transport::Paused;
        }
    }

    pub fn stop(&mut self) {
        self.leave(false);
        self.halt(Halt::Start);
    }

    /// 從頭播這一首
    pub fn start(&mut self, id: u32) {
        self.leave(false);
        self.enter(id);
        self.transport = Transport::Buffering;
    }

    pub fn skip(&mut self, forward: bool) -> bool {
        if self.transport == Transport::Stopped && (self.like == Like::Upmpdcli || self.current.is_none()) {
            return false;
        }
        let to = if forward {
            self.next()
        } else {
            let i = self.current.and_then(|c| self.at(c)).unwrap_or(0);
            // 第一首的上一首是它自己
            self.items.get(i.saturating_sub(1)).map(|i| i.id)
        };
        match to {
            Some(id) => self.start(id),
            None => {
                self.leave(false);
                self.halt(self.like.end());
            }
        }
        true
    }

    /// 跳到第幾秒
    pub fn seek(&mut self, second: u32) -> bool {
        if self.transport == Transport::Stopped || self.current.is_none() {
            return false;
        }
        let end = self.length().unwrap_or(f64::MAX);
        self.pos = (second as f64).min(end);
        if self.transport == Transport::Playing || self.like == Like::OpenHome {
            self.transport = Transport::Buffering;
        }
        true
    }

    /// 現在這首多長：檔頭寫的，沒有就是 DIDL 的
    pub fn length(&self) -> Option<f64> {
        let id = self.current?;
        let from_file = self.form.as_ref().filter(|(i, ..)| *i == id).map(|f| f.2).filter(|s| *s > 0.0);
        from_file.or_else(|| self.items[self.at(id)?].track.seconds)
    }

    pub fn view(&self) -> View {
        let known = self.form.as_ref().is_some_and(|f| Some(f.0) == self.current) && self.transport != Transport::Stopped;
        View {
            transport: self.transport,
            id: self.current,
            pos: self.pos,
            length: self.length().filter(|_| known).unwrap_or(0.0),
            tracks: self.tracks,
            ids: self.items.iter().map(|i| i.id).collect(),
            token: self.token,
            repeat: self.repeat,
            shuffle: self.shuffle,
        }
    }

    /// 換來源再回來，upmpdcli 會把整份清單重新編號
    pub fn renumber(&mut self) {
        let at = self.current.and_then(|c| self.at(c));
        for i in &mut self.items {
            self.last_id += 1;
            i.id = self.last_id;
        }
        self.current = at.map(|i| self.items[i].id);
        self.token += 1;
    }

    pub fn details(&self) -> Details {
        match (&self.form, self.current, self.transport) {
            (_, _, Transport::Stopped) => Details::default(),
            (Some((id, d, _)), Some(c), _) if *id == c => Details { duration: self.length().unwrap_or(0.0) as u32, ..d.clone() },
            _ => Details::default(),
        }
    }

    fn enter(&mut self, id: u32) {
        self.current = Some(id);
        self.pos = 0.0;
        self.tracks += 1;
    }

    /// 記下離開的這一首
    fn leave(&mut self, ended: bool) {
        if self.transport == Transport::Stopped {
            return;
        }
        if let Some(i) = self.current.and_then(|c| self.at(c)) {
            let it = &self.items[i];
            self.played.push(Played { id: it.id, uri: it.uri.clone(), seconds: self.pos, ended });
        }
    }

    fn halt(&mut self, how: Halt) {
        self.transport = Transport::Stopped;
        match how {
            Halt::End => {}
            Halt::Start => self.pos = 0.0,
            Halt::Next => {
                self.current = self.next();
                self.pos = 0.0;
            }
            Halt::First => {
                self.current = self.items.first().map(|i| i.id);
                self.pos = 0.0;
            }
            Halt::Blank => {
                self.current = None;
                self.pos = 0.0;
            }
        }
        let (a, b) = (self.load.take(), self.ahead.take());
        self.keep(a);
        self.keep(b);
    }

    /// 停掉這次拿檔，把紀錄收起來
    fn keep(&mut self, l: Option<Load>) {
        if let Some(l) = l {
            l.task.abort();
            let log = lock(&l.got).log.clone();
            if !log.uri.is_empty() {
                self.old.push(log);
            }
        }
    }

    /// 全部拿檔的紀錄，照開始的順序
    pub fn fetches(&self) -> Vec<Fetch> {
        let live = [&self.load, &self.ahead].into_iter().flatten().map(|l| lock(&l.got).log.clone()).filter(|l| !l.uri.is_empty());
        self.old.iter().cloned().chain(live).collect()
    }

    /// 接下來是哪一首。隨機的話決定了就不變，到清單變或換歌為止
    fn next(&mut self) -> Option<u32> {
        let id = self.current?;
        let i = self.at(id)?;
        if !self.shuffle {
            let n = self.items.get(i + 1).or(if self.repeat { self.items.first() } else { None });
            return n.map(|n| n.id);
        }
        match self.pick {
            Some((c, t, n)) if c == id && t == self.token => n,
            _ => {
                let rest: Vec<u32> = self.items.iter().map(|i| i.id).filter(|n| *n != id).collect();
                let n = fastrand::choice(&rest).copied().or(self.repeat.then_some(id));
                self.pick = Some((id, self.token, n));
                n
            }
        }
    }

    fn fetch(&self, id: u32, from: u64, cfg: &Config) -> Option<Load> {
        let uri = self.items[self.at(id)?].uri.clone();
        let got = Arc::new(Mutex::new(Got { from, n: 0, used: from, ..Got::default() }));
        let task = tokio::spawn(fetch(uri, cfg.from.unwrap_or(cfg.ip), got.clone(), cfg.buffer, cfg.keep));
        Some(Load { id, got, task })
    }

    /// 往前走 `step` 秒（已經乘過倍率）
    pub fn tick(&mut self, mut step: f64, cfg: &Config, faults: &Faults, standby: bool) {
        if standby && faults.asleep != Asleep::Plays && self.transport != Transport::Stopped {
            self.stop();
        }
        // 一次可能走過好幾首；清單再長也不會卡住
        for _ in 0..10_000 {
            let Some(id) = self.current.filter(|_| self.transport != Transport::Stopped) else { return };
            if self.load.as_ref().is_none_or(|l| l.id != id) {
                let old = self.load.take();
                self.keep(old);
                self.load = self.ahead.take_if(|a| a.id == id).or_else(|| self.fetch(id, 0, cfg));
            }
            let Some(load) = &self.load else { return };
            let got = load.got.clone();
            let mut g = lock(&got);
            if self.form.as_ref().is_none_or(|f| f.0 != id) && (g.head.len() >= 4096 || g.done) {
                let t = &self.items[self.at(id).unwrap_or(0)].track;
                let (d, s) = form(&g.head, t, g.total);
                self.form = Some((id, d, s));
            }
            // 拿不到的跳過，像 mpd 那樣
            if g.failed {
                drop(g);
                self.leave(false);
                match self.next().filter(|n| *n != id) {
                    Some(n) => self.enter(n),
                    None => return self.halt(cfg.end.unwrap_or(self.like.end())),
                }
                continue;
            }
            if self.form.as_ref().is_none_or(|f| f.0 != id) {
                if self.transport == Transport::Playing {
                    self.transport = Transport::Buffering;
                }
                return;
            }
            let end = self.length().unwrap_or(0.0);
            // 拿到的位元組夠播到第幾秒
            let byte = |s: f64| g.total.map(|t| (t as f64 * s / end.max(0.001)) as u64);
            let here = byte(self.pos).unwrap_or(0);
            if here < g.from || (!g.done && here > g.from + g.n + 256 * 1024) {
                // 跳到還沒拿的地方：從那裡重拿
                drop(g);
                let old = self.load.take();
                self.keep(old);
                self.load = self.fetch(id, here, cfg);
                return;
            }
            g.used = here;
            let ready = match (g.done, g.total) {
                (true, _) => end,
                (_, Some(t)) => end * (g.from + g.n) as f64 / t.max(1) as f64,
                (_, None) => if g.n > 0 { end } else { 0.0 },
            };
            let done = g.done;
            drop(g);
            if done {
                let next = self.next().filter(|_| cfg.prefetch);
                if self.ahead.as_ref().map(|a| a.id) != next {
                    let old = self.ahead.take();
                    self.keep(old);
                    self.ahead = next.and_then(|n| self.fetch(n, 0, cfg));
                }
            }
            if self.transport == Transport::Paused {
                return;
            }
            let go = step.min(ready - self.pos).max(0.0);
            self.pos += go;
            step -= go;
            if self.pos + 1e-6 < end || !done {
                self.transport = if self.pos + 1e-6 < ready || step <= 0.0 { Transport::Playing } else { Transport::Buffering };
                return;
            }
            self.pos = end;
            self.leave(true);
            if let Some(how) = faults.halt {
                return self.halt(how);
            }
            match self.next() {
                // mpd 預抓下一首失敗，就停在這一首
                Some(_) if self.like == Like::Upmpdcli && self.ahead.as_ref().is_some_and(|a| lock(&a.got).failed) => {
                    return self.halt(Halt::Start)
                }
                Some(n) => self.enter(n),
                None => return self.halt(cfg.end.unwrap_or(self.like.end())),
            }
        }
    }
}

/// 檔頭寫的格式與長度；認不得的用 DIDL 寫的
fn form(b: &[u8], t: &Track, total: Option<u64>) -> (Details, f64) {
    let codec = t.mime.trim_start_matches("audio/").trim_start_matches("x-").to_ascii_uppercase();
    let lossless = ["FLAC", "WAV", "AIFF", "ALAC", "DSF", "DFF"].contains(&&*codec);
    let mut d = Details { bits: t.bits.unwrap_or(16), rate: t.rate.unwrap_or(0), lossless, codec, ..Details::default() };
    let u32le = |i: usize| b.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let mut seconds = t.seconds.unwrap_or(0.0);
    if b.starts_with(b"fLaC") && b.len() >= 26 {
        d.rate = (b[18] as u32) << 12 | (b[19] as u32) << 4 | (b[20] as u32) >> 4;
        d.bits = (((b[20] as u32) & 1) << 4 | (b[21] as u32) >> 4) + 1;
        let n = ((b[21] as u64) & 15) << 32 | u32::from_be_bytes([b[22], b[23], b[24], b[25]]) as u64;
        seconds = n as f64 / d.rate.max(1) as f64;
        (d.lossless, d.codec) = (true, "FLAC".into());
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE") {
        let mut i = 12;
        while let (Some(k), Some(n)) = (b.get(i..i + 4), u32le(i + 4)) {
            if k == b"fmt " {
                d.rate = u32le(i + 12).unwrap_or(0);
                d.bitrate = u32le(i + 16).unwrap_or(0) * 8;
                d.bits = u32le(i + 20).unwrap_or(0) >> 16;
            } else if k == b"data" {
                seconds = n as f64 * 8.0 / d.bitrate.max(1) as f64;
                break;
            }
            i += 8 + n as usize + (n & 1) as usize;
        }
        (d.lossless, d.codec) = (true, "WAV".into());
    }
    if let (0, Some(n), true) = (d.bitrate, total, seconds > 0.0) {
        d.bitrate = (n as f64 * 8.0 / seconds) as u32;
    }
    (d, seconds)
}

/// 像真的播放機那樣拿檔：帶 Range，斷了從斷的地方接，最多三次。
/// `buffer` 是最多比播到的地方多拿多少，像記憶體很小的播放機
async fn fetch(uri: String, ip: Ipv4Addr, got: Arc<Mutex<Got>>, buffer: Option<u64>, keep: bool) {
    let from = lock(&got).from;
    lock(&got).log = Fetch { uri: uri.clone(), range: format!("bytes={from}-"), from, ..Fetch::default() };
    for again in 0..4 {
        if again > 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        match pull(&uri, ip, &got, buffer, keep).await {
            Some(true) => {
                let mut g = lock(&got);
                (g.done, g.log.done) = (true, true);
                return;
            }
            // 它說不行，再問也一樣
            Some(false) => break,
            None => {}
        }
    }
    lock(&got).failed = true;
}

/// `None` 是斷了，可以再試
async fn pull(uri: &str, ip: Ipv4Addr, got: &Mutex<Got>, buffer: Option<u64>, keep: bool) -> Option<bool> {
    let Some(url) = Url::parse(uri) else { return Some(false) };
    let at = {
        let g = lock(got);
        g.from + g.n
    };
    // 從自己的位址拿：給檔的只認播放機的位址
    let conn = TcpSocket::new_v4().ok()?;
    conn.bind((ip, 0).into()).ok()?;
    let to = tokio::net::lookup_host((url.host.as_str(), url.port)).await.ok()?.find(SocketAddr::is_ipv4)?;
    let mut conn = BufReader::new(conn.connect(to).await.ok()?);
    let ask = format!("GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: fake-lumin\r\nRange: bytes={at}-\r\nConnection: close\r\n\r\n", url.path, url.authority());
    conn.write_all(ask.as_bytes()).await.ok()?;
    let mut left = 64 * 1024;
    let first = crate::http::line(&mut conn, &mut left).await.ok()?;
    let status: u16 = first.split(' ').nth(1)?.parse().ok()?;
    let mut headers = Vec::new();
    loop {
        let l = crate::http::line(&mut conn, &mut left).await.ok()?;
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    let size: Option<u64> = header(&headers, "content-length").and_then(|n| n.parse().ok());
    let total = match status {
        206 => header(&headers, "content-range").and_then(|r| r.rsplit('/').next()?.parse().ok()),
        _ => size,
    };
    {
        let mut g = lock(got);
        g.log.status = status;
        g.log.content_type = header(&headers, "content-type").unwrap_or_default().into();
        g.log.total = total;
        g.total = total;
        // 不理 Range 的伺服器會從頭給；接不起來就當作失敗
        if !(status == 206 || status == 200 && at == 0) {
            return Some(false);
        }
    }
    let mut left = size;
    let mut buf = vec![0; 32 * 1024];
    loop {
        let full = || buffer.is_some_and(|b| {
            let g = lock(got);
            g.from + g.n >= g.used + b
        });
        while full() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let n = conn.read(&mut buf).await.ok()?;
        if n == 0 {
            // 沒寫長度的，關掉就是結束
            return if left.is_none_or(|l| l == 0) { Some(true) } else { None };
        }
        let mut g = lock(got);
        if g.from == 0 && g.head.len() < 4096 {
            let want = n.min(4096 - g.head.len());
            g.head.extend(&buf[..want]);
        }
        g.n += n as u64;
        if keep {
            g.log.body.extend(&buf[..n]);
        }
        if let Some(l) = &mut left {
            *l = l.saturating_sub(n as u64);
            if *l == 0 {
                return Some(true);
            }
        }
    }
}
