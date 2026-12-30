//! 兩個小伺服器（網頁、給播放機拿檔）共用的：讀一個要求的開頭、回一個答案。

use std::io;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

pub type Conn = BufReader<TcpStream>;

pub struct Ask {
    pub method: String,
    /// 問號前面的
    pub path: String,
    pub query: String,
    headers: Vec<(String, String)>,
}

impl Ask {
    pub async fn read(conn: &mut Conn) -> Option<Ask> {
        let mut head = conn.take(32 * 1024);
        let mut lines = Vec::new();
        loop {
            let mut l = String::new();
            head.read_line(&mut l).await.ok()?;
            if !l.ends_with('\n') {
                return None;
            }
            let l = l.trim_end();
            if l.is_empty() {
                break;
            }
            lines.push(l.to_owned());
        }
        let mut first = lines.first()?.split(' ');
        let (method, url) = (first.next()?.to_owned(), first.next()?);
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let headers = lines[1..].iter().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()));
        Some(Ask { method, path: path.to_owned(), query: query.to_owned(), headers: headers.collect() })
    }

    /// `name` 要小寫
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn length(&self) -> u64 {
        self.header("content-length").and_then(|n| n.parse().ok()).unwrap_or(0)
    }

    pub fn arg(&self, name: &str) -> &str {
        self.query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == name).map_or("", |(_, v)| v)
    }

    pub async fn body(&self, conn: &mut Conn, max: u64) -> Option<Vec<u8>> {
        let n = self.length();
        let mut b = vec![0; usize::try_from(n).ok().filter(|_| n <= max)?];
        conn.read_exact(&mut b).await.ok()?;
        Some(b)
    }
}

/// 回一次就關。`head` 每行要自己加 `\r\n`
pub async fn reply(conn: &mut Conn, status: &str, head: &str, body: &[u8]) -> io::Result<()> {
    let out = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{head}\r\n", body.len());
    let conn = conn.get_mut();
    conn.write_all(out.as_bytes()).await?;
    conn.write_all(body).await?;
    conn.shutdown().await
}
