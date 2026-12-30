//! 給播放機拿測試音的小伺服器，順便看它怎麼拿：要哪一段、多快、提前多久、斷了怎麼辦。
//!
//! 網址帶亂數；音檔只有那台播放機的位址拿得到。封面例外：LUMIN 的 App 在手機或平板上，
//! 是它自己來拿還是播放機替它拿，正是要問的事。

use crate::http::{reply, Ask, Conn};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// 我們放進清單的網址都有這一段：不管怎麼中斷，都認得出哪幾首是我們的
pub const MARK: &str = "/rondo-check/";
pub const COVER: &str = "cover.jpg";

#[derive(Clone)]
pub enum Body {
    Bytes(Arc<Vec<u8>>),
    File(PathBuf, u64),
}

impl Body {
    fn len(&self) -> u64 {
        match self {
            Body::Bytes(b) => b.len() as u64,
            Body::File(_, n) => *n,
        }
    }
}

/// 故意出的毛病
#[derive(Clone, Copy, Default)]
pub struct Trick {
    /// 每秒最多幾個位元組
    pub rate: Option<f64>,
    /// 送到第幾個位元組就斷線，之後這麼久都不理它
    pub cut: Option<(u64, Duration)>,
}

/// 來拿過一次
#[derive(Clone, Debug)]
pub struct Hit {
    pub name: String,
    pub at: Instant,
    pub method: String,
    /// 有沒有寫 Range，從哪裡開始
    pub range: Option<u64>,
    pub agent: String,
    /// 是播放機來拿的，不是別台
    pub player: bool,
    pub status: u16,
    /// 什麼時候送到第幾個位元組（檔案裡的位置）
    pub sent: Vec<(Instant, u64)>,
    pub end: Option<Instant>,
    /// 我們故意斷的
    pub cut: bool,
}

struct Item {
    mime: String,
    body: Body,
    trick: Trick,
    /// 斷過了，到什麼時候才再理它
    away: Option<Instant>,
}

#[derive(Default)]
struct Shelf {
    items: HashMap<String, Item>,
    hits: Vec<Hit>,
}

pub struct Feed {
    pub base: String,
    shelf: Arc<Mutex<Shelf>>,
    task: JoinHandle<()>,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn lock(m: &Mutex<Shelf>) -> MutexGuard<'_, Shelf> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Feed {
    /// 只在 `local` 這張網卡上開
    pub async fn start(local: IpAddr, player: IpAddr) -> io::Result<Feed> {
        let l = TcpListener::bind(SocketAddr::new(local, 0)).await?;
        let token: String = std::iter::repeat_with(fastrand::alphanumeric).take(16).collect();
        let root = format!("{MARK}{token}/");
        let base = format!("http://{}{root}", l.local_addr()?);
        let shelf = Arc::new(Mutex::new(Shelf::default()));
        let mine = shelf.clone();
        let task = tokio::spawn(async move {
            loop {
                match l.accept().await {
                    Ok((conn, from)) => {
                        // 系統替我們先收著的愈少，量到的「它拿了多少」愈準
                        let _ = socket2::SockRef::from(&conn).set_send_buffer_size(128 * 1024);
                        let (shelf, root) = (mine.clone(), root.clone());
                        let player = from.ip() == player;
                        tokio::spawn(async move { serve(BufReader::new(conn), &shelf, &root, player).await });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        });
        Ok(Feed { base, shelf, task })
    }

    pub fn put(&self, name: &str, mime: &str, body: Body, trick: Trick) -> String {
        lock(&self.shelf).items.insert(name.into(), Item { mime: mime.into(), body, trick, away: None });
        self.url(name)
    }

    pub fn url(&self, name: &str) -> String {
        format!("{}{name}", self.base)
    }

    pub fn drop_all(&self) {
        lock(&self.shelf).items.retain(|k, _| k == COVER);
    }

    /// 播放機來拿這個檔的每一次
    pub fn hits(&self, name: &str) -> Vec<Hit> {
        lock(&self.shelf).hits.iter().filter(|h| h.name == name && h.player).cloned().collect()
    }

    pub fn all(&self) -> Vec<Hit> {
        lock(&self.shelf).hits.clone()
    }
}

/// `bytes=5-`、`bytes=5-9`；結尾是不含的
fn range(r: &str, all: u64) -> Option<(u64, u64)> {
    let (a, b) = r.trim().strip_prefix("bytes=")?.split_once('-')?;
    if a.is_empty() {
        return Some((all.saturating_sub(b.parse().ok()?), all));
    }
    let end = if b.is_empty() { all } else { b.parse::<u64>().ok()?.saturating_add(1).min(all) };
    Some((a.parse().ok()?, end))
}

async fn serve(mut conn: Conn, shelf: &Mutex<Shelf>, root: &str, player: bool) {
    let Some(ask) = Ask::read(&mut conn).await else { return };
    let Some(name) = ask.path.strip_prefix(root) else {
        let _ = reply(&mut conn, "404 Not Found", "", b"").await;
        return;
    };
    let found = {
        let mut s = lock(shelf);
        s.hits.push(Hit {
            name: name.into(),
            at: Instant::now(),
            method: ask.method.clone(),
            range: ask.header("range").and_then(|r| range(r, u64::MAX)).map(|r| r.0),
            agent: ask.header("user-agent").unwrap_or_default().chars().take(80).collect(),
            player,
            status: 0,
            sent: Vec::new(),
            end: None,
            cut: false,
        });
        let at = s.hits.len() - 1;
        let it = s.items.get(name).filter(|_| player || name == COVER);
        if it.and_then(|i| i.away).is_some_and(|t| Instant::now() < t) {
            return;
        }
        let it = it.map(|i| (i.mime.clone(), i.body.clone(), Trick { cut: i.trick.cut.filter(|_| i.away.is_none()), ..i.trick }));
        (at, it)
    };
    let (at, it) = found;
    let done = |status: u16| {
        let mut s = lock(shelf);
        s.hits[at].status = status;
        s.hits[at].end = Some(Instant::now());
    };
    let Some((mime, body, trick)) = it else {
        done(404);
        let _ = reply(&mut conn, "404 Not Found", "", b"").await;
        return;
    };
    let all = body.len();
    let part = ask.header("range").and_then(|r| range(r, all));
    if part.is_some_and(|(a, b)| a >= b) {
        done(416);
        let _ = reply(&mut conn, "416 Range Not Satisfiable", &format!("Content-Range: bytes */{all}\r\n"), b"").await;
        return;
    }
    let (from, to) = part.unwrap_or((0, all));
    let status = if part.is_some() { 206 } else { 200 };
    lock(shelf).hits[at].status = status;
    let mut head = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nConnection: close\r\nContent-Length: {}\r\n",
        to - from
    );
    if part.is_some() {
        head.push_str(&format!("Content-Range: bytes {from}-{}/{all}\r\n", to - 1));
    }
    head.push_str("\r\n");
    if conn.get_mut().write_all(head.as_bytes()).await.is_err() || ask.method == "HEAD" {
        return done(status);
    }
    let _ = send(&mut conn, shelf, name, at, body, (from, to), trick).await;
    lock(shelf).hits[at].end = Some(Instant::now());
}

async fn send(conn: &mut Conn, shelf: &Mutex<Shelf>, name: &str, at: usize, body: Body, (from, to): (u64, u64), trick: Trick) -> io::Result<()> {
    let mut file = match &body {
        Body::File(p, _) => {
            let mut f = tokio::fs::File::open(p).await?;
            f.seek(io::SeekFrom::Start(from)).await?;
            Some(f)
        }
        Body::Bytes(_) => None,
    };
    let start = Instant::now();
    let mut pos = from;
    let mut buf = vec![0; 32 * 1024];
    while pos < to {
        if let Some((_, away)) = trick.cut.filter(|c| pos >= c.0) {
            let mut s = lock(shelf);
            s.hits[at].cut = true;
            // 只斷一次
            if let Some(i) = s.items.get_mut(name).filter(|i| i.away.is_none()) {
                i.away = Some(Instant::now() + away);
            }
            // 硬斷，不是好好說再見
            let _ = socket2::SockRef::from(conn.get_ref()).set_linger(Some(Duration::ZERO));
            return Ok(());
        }
        let n = (to - pos).min(buf.len() as u64) as usize;
        let n = match (&body, &mut file) {
            (Body::Bytes(b), _) => {
                conn.get_mut().write_all(&b[pos as usize..pos as usize + n]).await?;
                n
            }
            (_, Some(f)) => {
                let n = f.read(&mut buf[..n]).await?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                conn.get_mut().write_all(&buf[..n]).await?;
                n
            }
            _ => return Ok(()),
        };
        pos += n as u64;
        lock(shelf).hits[at].sent.push((Instant::now(), pos));
        if let Some(rate) = trick.rate {
            let due = Duration::from_secs_f64((pos - from) as f64 / rate.max(1.0));
            tokio::time::sleep(due.saturating_sub(start.elapsed())).await;
        }
    }
    conn.get_mut().shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(range("bytes=0-", 10), Some((0, 10)));
        assert_eq!(range("bytes=3-4", 10), Some((3, 5)));
        assert_eq!(range("bytes=3-99", 10), Some((3, 10)));
        assert_eq!(range("bytes=-4", 10), Some((6, 10)));
        assert_eq!(range("bytes=20-", 10), Some((20, 10)));
        assert_eq!(range("items=1-", 10), None);
    }
}
