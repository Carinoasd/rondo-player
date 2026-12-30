//! 讓 mpv 讀得到 SACD：在這台電腦裡（127.0.0.1）開一個只給自己用的位址，把雙聲道區當成一個很長的 W64 檔。
//!
//! W64 每個取樣的位置都算得出來，所以跳到哪裡都一樣快，也不必寫任何暫存檔；要哪一段才讀、才解壓縮哪一段。
//! 網址裡有每次啟動都不同的亂數，別的程式猜不到；只認得經過 [`url`] 登記的檔案。
use super::frames::{Disc, Reader, Shelf, SIZE};
use super::pcm::{self, EDGE};
use super::toc;
use crate::db::lock;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// 換成 PCM 之後的取樣率。
pub const RATE: u32 = 352_800;
/// 一格換成幾個位元組：每個聲道 4704 個取樣，每個取樣 4 個位元組，兩個聲道。
const FRAME: u64 = SIZE as u64 * 4;
/// 同時的連線；多的等一下再試
const MOST: usize = 64;

static SHELF: LazyLock<Mutex<Shelf>> = LazyLock::new(Mutex::default);

pub fn disc(path: &Path) -> toc::Result<Arc<Disc>> {
    // 開檔可能要等很久（網路硬碟斷線），不能讓別張也跟著等
    let m = std::fs::metadata(path)?;
    let now = (m.len(), m.modified()?);
    if let Some(d) = lock(&SHELF).get(path, now) {
        return Ok(d);
    }
    let d = Arc::new(Disc::open(path)?);
    lock(&SHELF).put(path, now, d.clone());
    Ok(d)
}

struct Server {
    port: u16,
    key: String,
    /// 檔案與它的編號
    known: Mutex<(HashMap<PathBuf, usize>, Vec<PathBuf>)>,
    busy: AtomicUsize,
}

static SERVER: LazyLock<Option<Arc<Server>>> = LazyLock::new(|| {
    let start = || -> Result<Arc<Server>, String> {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
        let port = l.local_addr().map_err(|e| e.to_string())?.port();
        let me = Arc::new(Server { port, key: crate::remote::hex(&crate::remote::random::<16>()?), known: Mutex::default(), busy: AtomicUsize::new(0) });
        let s = me.clone();
        std::thread::Builder::new().name("sacd".into()).spawn(move || s.listen(&l)).map_err(|e| e.to_string())?;
        Ok(me)
    };
    start().inspect_err(|e| crate::log(&format!("SACD 的讀取服務開不起來：{e}"))).ok()
});

/// 給 mpv 的網址；開不起來時是 None。
pub fn url(path: &str) -> Option<String> {
    let s = SERVER.as_ref()?;
    let mut k = lock(&s.known);
    let path = PathBuf::from(path);
    let n = match k.0.get(&path) {
        Some(n) => *n,
        None => {
            let n = k.1.len();
            k.1.push(path.clone());
            k.0.insert(path, n);
            n
        }
    };
    Some(format!("http://127.0.0.1:{}/{}/{n}.w64", s.port, s.key))
}

impl Server {
    fn listen(self: &Arc<Self>, l: &TcpListener) {
        for s in l.incoming() {
            let Ok(s) = s else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            while self.busy.load(Ordering::SeqCst) >= MOST {
                std::thread::sleep(Duration::from_millis(20));
            }
            self.busy.fetch_add(1, Ordering::SeqCst);
            let me = self.clone();
            let made = std::thread::Builder::new().name("sacd-read".into()).spawn(move || {
                // 壞檔可能觸發程式錯誤，不能讓名額漏掉
                let _ = crate::steady::quiet(|| Some(me.answer(&s)));
                me.busy.fetch_sub(1, Ordering::SeqCst);
            });
            if made.is_err() {
                self.busy.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    fn file(&self, target: &str) -> Option<PathBuf> {
        let (key, name) = target.strip_prefix('/')?.split_once('/')?;
        let same = key.len() == self.key.len() && key.bytes().zip(self.key.bytes()).fold(0, |x, (a, b)| x | (a ^ b)) == 0;
        lock(&self.known).1.get(name.strip_suffix(".w64")?.parse::<usize>().ok()?).filter(|_| same).cloned()
    }

    fn answer(&self, s: &TcpStream) -> io::Result<()> {
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut r = BufReader::new(s.take(16 << 10));
        let mut line = String::new();
        r.read_line(&mut line)?;
        let mut w = line.split_whitespace();
        let (method, target) = (w.next().unwrap_or_default().to_string(), w.next().unwrap_or_default().to_string());
        let (mut from, mut to) = (None, None);
        loop {
            let mut h = String::new();
            if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
                break;
            }
            if let Some((_, v)) = h.split_once(':').filter(|x| x.0.eq_ignore_ascii_case("range")) {
                let (a, b) = v.trim().strip_prefix("bytes=").and_then(|v| v.split_once('-')).unwrap_or_default();
                (from, to) = (a.trim().parse::<u64>().ok(), b.trim().parse::<u64>().ok());
            }
        }
        let mut out = s;
        let refuse = |mut s: &TcpStream, code: &str| write!(s, "HTTP/1.1 {code}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let Some(path) = self.file(&target).filter(|_| matches!(method.as_str(), "GET" | "HEAD")) else { return refuse(s, "404 Not Found") };
        let d = match disc(&path) {
            Ok(d) => d,
            Err(e) => {
                crate::log(&format!("SACD 讀不到：{e:?}"));
                return refuse(s, "404 Not Found");
            }
        };
        let mut v = View::new(d)?;
        let len = v.len();
        let (a, b) = (from.unwrap_or(0), to.map_or(len, |t| t.saturating_add(1).min(len)));
        if a >= len || b <= a {
            return write!(out, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{len}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
        let head = if from.is_some() { format!("206 Partial Content\r\nContent-Range: bytes {a}-{}/{len}", b - 1) } else { "200 OK".into() };
        write!(out, "HTTP/1.1 {head}\r\nContent-Type: audio/x-w64\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b - a)?;
        if method == "HEAD" {
            return Ok(());
        }
        // 暫停時 mpv 不收，等多久都要等；mpv 結束時連線自己會斷
        let mut at = a;
        while at < b {
            let part = v.part(at).inspect_err(|e| crate::log(&format!("SACD 讀到一半失敗：{e}")))?;
            let n = (part.len() as u64).min(b - at) as usize;
            out.write_all(&part[..n])?;
            at += n as u64;
        }
        Ok(())
    }
}

// ---------- 看起來像一個檔案 ----------

/// 每一種區塊的名稱都是 16 個位元組。
const RIFF: [u8; 16] = [0x72, 0x69, 0x66, 0x66, 0x2e, 0x91, 0xcf, 0x11, 0xa5, 0xd6, 0x28, 0xdb, 0x04, 0xc1, 0x00, 0x00];
const TAIL: [u8; 12] = [0xf3, 0xac, 0xd3, 0x11, 0x8c, 0xd1, 0x00, 0xc0, 0x4f, 0x8e, 0xdb, 0x8a];
const HEAD: usize = 40 + 40 + 24;

fn head(data: u64) -> Vec<u8> {
    let id = |name: &[u8; 4]| [&name[..], &TAIL].concat();
    let mut h = Vec::with_capacity(HEAD);
    h.extend_from_slice(&RIFF);
    h.extend_from_slice(&(HEAD as u64 + data).to_le_bytes());
    h.extend_from_slice(&id(b"wave"));
    h.extend_from_slice(&id(b"fmt "));
    // 名稱與長度也算在裡面；補到 8 的倍數
    h.extend_from_slice(&40u64.to_le_bytes());
    for x in [3u16, 2] {
        h.extend_from_slice(&x.to_le_bytes());
    }
    for x in [RATE, RATE * 8] {
        h.extend_from_slice(&x.to_le_bytes());
    }
    for x in [8u16, 32] {
        h.extend_from_slice(&x.to_le_bytes());
    }
    h.extend_from_slice(&id(b"data"));
    h.extend_from_slice(&(24 + data).to_le_bytes());
    h
}

/// 整個雙聲道區換成 PCM 之後的樣子。
pub struct View {
    disc: Arc<Disc>,
    head: Vec<u8>,
    r: Reader,
    out: Vec<f32>,
}

impl View {
    pub fn new(disc: Arc<Disc>) -> io::Result<Self> {
        let r = Reader::new(&disc).map_err(|e| io::Error::other(format!("{e:?}")))?;
        Ok(Self { head: head(disc.frames as u64 * FRAME), r, disc, out: vec![0.0; SIZE] })
    }

    /// 至少有檔頭，不會是空的。
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u64 {
        self.head.len() as u64 + self.disc.frames as u64 * FRAME
    }

    /// 從 `at` 起的一段，最多到這一格結束；到檔尾之後是空的。
    pub fn part(&mut self, at: u64) -> io::Result<Vec<u8>> {
        if at >= self.len() {
            return Ok(Vec::new());
        }
        let top = self.head.len() as u64;
        if at < top {
            return Ok(self.head[at as usize..].to_vec());
        }
        let (n, skip) = ((at - top) / FRAME, ((at - top) % FRAME) as usize);
        self.pcm(n as i64)?;
        let mut b = Vec::with_capacity(FRAME as usize);
        for x in &self.out {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.drain(..skip);
        Ok(b)
    }

    /// 前後一格也要用到：濾波器左右對稱，接起來才沒有痕跡。
    fn pcm(&mut self, n: i64) -> io::Result<()> {
        const { assert!(EDGE * 2 <= SIZE) };
        let mut src = Vec::with_capacity(SIZE + EDGE * 4);
        src.extend_from_slice(&self.r.frame(n - 1)?.0[SIZE - EDGE * 2..]);
        src.extend_from_slice(&self.r.frame(n)?.0);
        src.extend_from_slice(&self.r.frame(n + 1)?.0[..EDGE * 2]);
        pcm::convert(&src, &mut self.out);
        Ok(())
    }
}
