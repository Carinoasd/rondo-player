//! 模擬機用的小 HTTP 伺服器，還有給測試放音檔的 [`Files`]。

use crate::http::{header, line};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 自己的執行緒與 runtime：測試卡住自己的 runtime 時，播放機照樣在走
pub(crate) struct Thread {
    stop: Option<oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Thread {
    /// `run` 先準備好再回報 `ready`，`start` 等到那時才回來
    pub fn start<F, T>(run: impl FnOnce(std::sync::mpsc::Sender<io::Result<T>>) -> F + Send + 'static) -> io::Result<(Thread, T)>
    where
        F: Future<Output = ()>,
        T: Send + 'static,
    {
        let (ready, wait) = std::sync::mpsc::channel();
        let (stop, stopped) = oneshot::channel();
        let join = std::thread::Builder::new().name("fake".into()).spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => return drop(ready.send(Err(e))),
            };
            rt.block_on(async {
                tokio::select! {
                    () = run(ready) => {}
                    _ = stopped => {}
                }
            });
        })?;
        let me = Thread { stop: Some(stop), join: Some(join) };
        let got = wait.recv().map_err(|_| io::Error::other("模擬機沒有開起來"))??;
        Ok((me, got))
    }
}

impl Drop for Thread {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub(crate) struct Ask {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Ask {
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }

    pub async fn read(conn: &mut BufReader<TcpStream>) -> Option<Ask> {
        let mut left = 64 * 1024;
        let first = line(conn, &mut left).await.ok()?;
        let mut p = first.split(' ');
        let (method, path) = (p.next()?.to_owned(), p.next()?.to_owned());
        let mut headers = Vec::new();
        loop {
            let l = line(conn, &mut left).await.ok()?;
            if l.is_empty() {
                break;
            }
            let (k, v) = l.split_once(':')?;
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
        let n: usize = header(&headers, "content-length").and_then(|n| n.parse().ok()).unwrap_or(0);
        if n > 16 << 20 {
            return None;
        }
        let mut body = vec![0; n];
        conn.read_exact(&mut body).await.ok()?;
        Some(Ask { method, path, headers, body })
    }
}

/// 回一次就關
pub(crate) async fn reply(conn: &mut BufReader<TcpStream>, status: u16, head: &str, body: &[u8], chunked: bool) -> io::Result<()> {
    let word = if status < 300 { "OK" } else { "Error" };
    let mut out = format!("HTTP/1.1 {status} {word}\r\nConnection: close\r\n{head}").into_bytes();
    if chunked {
        out.extend(b"Transfer-Encoding: CHUNKED\r\n\r\n");
        for part in body.chunks(700) {
            out.extend(format!("{:X}\r\n", part.len()).bytes());
            out.extend(part);
            out.extend(b"\r\n");
        }
        out.extend(b"0\r\n\r\n");
    } else {
        out.extend(format!("Content-Length: {}\r\n\r\n", body.len()).bytes());
        out.extend(body);
    }
    let conn = conn.get_mut();
    conn.write_all(&out).await?;
    conn.shutdown().await
}

/// 誰來拿過什麼
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Served {
    pub path: String,
    pub method: String,
    pub range: Option<String>,
    /// 實際送出幾個位元組（送到一半被關掉的話是那時的數字）
    pub sent: u64,
}

#[derive(Default)]
struct Shelf {
    files: HashMap<String, (String, Arc<Vec<u8>>)>,
    served: Vec<Served>,
    /// 每秒最多幾個位元組
    rate: Option<u64>,
}

/// 給播放機拿音檔的小伺服器，會回 Range。只給測試用
pub struct Files {
    addr: SocketAddr,
    shelf: Arc<Mutex<Shelf>>,
    _thread: Thread,
}

impl Files {
    pub fn start(ip: Ipv4Addr) -> io::Result<Files> {
        let shelf = Arc::new(Mutex::new(Shelf::default()));
        let mine = shelf.clone();
        let (_thread, addr) = Thread::start(move |ready| async move {
            let l = match TcpListener::bind(SocketAddrV4::new(ip, 0)).await.and_then(|l| Ok((l.local_addr()?, l))) {
                Ok((addr, l)) => {
                    let _ = ready.send(Ok(addr));
                    l
                }
                Err(e) => return drop(ready.send(Err(e))),
            };
            loop {
                if let Ok((conn, _)) = l.accept().await {
                    tokio::spawn(serve(conn, mine.clone()));
                }
            }
        })?;
        Ok(Files { addr, shelf, _thread })
    }

    /// 放一個檔案，回傳網址。`name` 不要有空白
    pub fn put(&self, name: &str, mime: &str, bytes: Vec<u8>) -> String {
        lock(&self.shelf).files.insert(format!("/{name}"), (mime.to_owned(), Arc::new(bytes)));
        format!("http://{}/{name}", self.addr)
    }

    pub fn remove(&self, name: &str) {
        lock(&self.shelf).files.remove(&format!("/{name}"));
    }

    /// 限制速度，試播放機等資料的時候
    pub fn limit(&self, bytes_per_second: Option<u64>) {
        lock(&self.shelf).rate = bytes_per_second;
    }

    pub fn served(&self) -> Vec<Served> {
        lock(&self.shelf).served.clone()
    }
}

async fn serve(conn: TcpStream, shelf: Arc<Mutex<Shelf>>) {
    let mut conn = BufReader::new(conn);
    let Some(ask) = Ask::read(&mut conn).await else { return };
    let file = lock(&shelf).files.get(&ask.path).cloned();
    let range = ask.header("range").map(str::to_owned);
    let at = {
        let mut s = lock(&shelf);
        s.served.push(Served { path: ask.path.clone(), method: ask.method.clone(), range: range.clone(), sent: 0 });
        s.served.len() - 1
    };
    let Some((mime, bytes)) = file else {
        let _ = reply(&mut conn, 404, "", b"", false).await;
        return;
    };
    let all = bytes.len();
    let part = range.as_deref().and_then(|r| {
        let (a, b) = r.strip_prefix("bytes=")?.split_once('-')?;
        let a = a.parse::<usize>().ok()?;
        Some((a, b.parse::<usize>().map_or(all, |b| (b + 1).min(all))))
    });
    let (status, a, b) = match part {
        Some((a, b)) if a < b => (206, a, b),
        Some(_) => {
            let _ = reply(&mut conn, 416, &format!("Content-Range: bytes */{all}\r\n"), b"", false).await;
            return;
        }
        None => (200, 0, all),
    };
    let mut head = format!("HTTP/1.1 {status} OK\r\nContent-Type: {mime}\r\nAccept-Ranges: bytes\r\nConnection: close\r\nContent-Length: {}\r\n", b - a);
    if status == 206 {
        head.push_str(&format!("Content-Range: bytes {a}-{}/{all}\r\n", b - 1));
    }
    head.push_str("\r\n");
    let out = conn.get_mut();
    if out.write_all(head.as_bytes()).await.is_err() || ask.method == "HEAD" {
        return;
    }
    let rate = lock(&shelf).rate;
    let piece = rate.map_or(64 * 1024, |r| (r / 50).max(1) as usize);
    for part in bytes[a..b].chunks(piece) {
        if out.write_all(part).await.is_err() {
            return;
        }
        lock(&shelf).served[at].sent += part.len() as u64;
        if rate.is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let _ = out.shutdown().await;
}

/// 做一個真的 WAV：小小聲的正弦波，每一首的頻率不同，內容才不會一樣
pub fn wav(seconds: f64, rate: u32, hz: f64) -> Vec<u8> {
    let frames = (seconds * rate as f64).round() as u32;
    let data = frames * 4;
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend(b"RIFF");
    b.extend((36 + data).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend([1, 0, 2, 0]);
    b.extend(rate.to_le_bytes());
    b.extend((rate * 4).to_le_bytes());
    b.extend([4, 0, 16, 0]);
    b.extend(b"data");
    b.extend(data.to_le_bytes());
    for i in 0..frames {
        let v = ((i as f64 / rate as f64 * hz * std::f64::consts::TAU).sin() * 3000.0) as i16;
        b.extend(v.to_le_bytes());
        b.extend(v.to_le_bytes());
    }
    b
}
