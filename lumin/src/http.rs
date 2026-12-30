//! 只夠和播放機說話的 HTTP/1.1 用戶端：一問一答就關，有逾時，回應有上限。
//! 不轉址、不走代理、不說 https。

use crate::{Error, Result};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

/// 標頭全部加起來最多多大
const HEAD: usize = 64 * 1024;

/// `http://主機:埠/路徑`
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Url {
    pub host: String,
    pub port: u16,
    /// 從 `/` 開始，連問號後面
    pub path: String,
}

impl Url {
    /// 只收 `http://`。帳號密碼、IPv6、控制字元都不收
    pub fn parse(s: &str) -> Option<Url> {
        let s = s.trim();
        let rest = s.get(..7).filter(|p| p.eq_ignore_ascii_case("http://")).map(|_| &s[7..])?;
        if rest.chars().any(|c| c.is_control() || c == ' ') {
            return None;
        }
        let rest = rest.split('#').next().unwrap_or_default();
        let (host, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (host, port) = match host.rsplit_once(':') {
            Some((h, p)) => (h, p.parse().ok().filter(|p| *p != 0)?),
            None => (host, 80),
        };
        if host.is_empty() || host.contains(['@', '[', ']', ':', '\\']) {
            return None;
        }
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        Some(Url { host: host.to_owned(), port, path })
    }

    /// 描述檔裡寫的網址：完整的、`/` 開頭的，或相對於這個網址的
    pub fn join(&self, to: &str) -> Option<Url> {
        let to = to.trim();
        if to.contains("://") {
            return Url::parse(to);
        }
        if to.chars().any(|c| c.is_control() || c == ' ') {
            return None;
        }
        let path = if to.starts_with('/') {
            to.to_owned()
        } else {
            let dir = self.path.split('?').next().unwrap_or_default();
            format!("{}/{to}", dir.rsplit_once('/').map_or("", |(d, _)| d))
        };
        Some(Url { path, ..self.clone() })
    }

    /// 主機寫成 IPv4 的話
    pub fn ip(&self) -> Option<Ipv4Addr> {
        self.host.parse().ok()
    }

    /// 給 `Host:` 用的
    pub fn authority(&self) -> String {
        if self.port == 80 { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "http://{}{}", self.authority(), self.path)
    }
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    /// 名字都是小寫
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// 播放機的位址，與它看到的我們的位址（給播放機的網址要用這個）
    pub peer: IpAddr,
    pub local: IpAddr,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }
}

pub async fn get(url: &Url, wait: Duration, max: usize) -> Result<Reply> {
    ask("GET", url, &[], b"", wait, max).await
}

/// 問一次。`wait` 是從連線到收完的總時間，`max` 是回應本文最多多大
pub async fn ask(method: &str, url: &Url, headers: &[(&str, &str)], body: &[u8], wait: Duration, max: usize) -> Result<Reply> {
    tokio::time::timeout(wait, talk(method, url, headers, body, max)).await.map_err(|_| Error::Timeout)?
}

async fn talk(method: &str, url: &Url, headers: &[(&str, &str)], body: &[u8], max: usize) -> Result<Reply> {
    let conn = TcpStream::connect((url.host.as_str(), url.port)).await?;
    let _ = conn.set_nodelay(true);
    let (peer, local) = (conn.peer_addr()?.ip(), conn.local_addr()?.ip());
    let mut conn = BufReader::new(conn);
    let mut out = format!("{method} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nUser-Agent: UPnP/1.1 Rondo\r\n", url.path, url.authority());
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("\r\n");
    // 一次送完：有的播放機只讀一次就當作全部收到了
    let mut all = out.into_bytes();
    all.extend_from_slice(body);
    // 送到一半它就回絕並關掉時，回答可能已經在路上了，所以先不管錯誤
    let sent = conn.get_mut().write_all(&all).await;
    let read = answer(&mut conn, method, max).await;
    let (status, headers, body) = match (read, sent) {
        (Err(Error::Net(_)), Err(e)) => return Err(e.into()),
        (r, _) => r?,
    };
    Ok(Reply { status, headers, body, peer, local })
}

type Answer = (u16, Vec<(String, String)>, Vec<u8>);

async fn answer(conn: &mut BufReader<TcpStream>, method: &str, max: usize) -> Result<Answer> {
    let mut left = HEAD;
    let (status, headers) = loop {
        let first = line(conn, &mut left).await?;
        let status = status(&first).ok_or(Error::Bad("不是 HTTP"))?;
        let mut headers = Vec::new();
        loop {
            let l = line(conn, &mut left).await?;
            if l.is_empty() {
                break;
            }
            if let Some((k, v)) = l.split_once(':') {
                headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
            }
        }
        // 100 Continue 後面才是真的
        if !(100..200).contains(&status) {
            break (status, headers);
        }
    };
    if method == "HEAD" || status == 204 || status == 304 {
        return Ok((status, headers, Vec::new()));
    }
    // ohNet 寫成大寫的 CHUNKED
    let chunked = header(&headers, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked {
        chunks(conn, max).await?
    } else {
        match header(&headers, "content-length").map(str::parse::<u64>) {
            Some(Ok(n)) if n > max as u64 => return Err(Error::TooBig),
            Some(Ok(n)) => {
                let mut b = vec![0; n as usize];
                conn.read_exact(&mut b).await?;
                b
            }
            Some(Err(_)) => return Err(Error::Bad("Content-Length")),
            // 沒寫長度就讀到關掉為止
            None => {
                let mut b = Vec::new();
                conn.take(max as u64 + 1).read_to_end(&mut b).await?;
                if b.len() > max {
                    return Err(Error::TooBig);
                }
                b
            }
        }
    };
    Ok((status, headers, body))
}

fn status(first: &str) -> Option<u16> {
    let mut p = first.split_whitespace();
    p.next().filter(|v| v.starts_with("HTTP/"))?;
    p.next()?.parse().ok()
}

pub(crate) fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// 讀一行，去掉換行。`left` 是還能讀多少
pub(crate) async fn line<R: tokio::io::AsyncBufRead + Unpin>(conn: &mut R, left: &mut usize) -> Result<String> {
    let mut b = Vec::new();
    let n = (&mut *conn).take(*left as u64).read_until(b'\n', &mut b).await?;
    *left -= n;
    if b.pop() != Some(b'\n') {
        return Err(if *left == 0 { Error::TooBig } else { Error::Net(std::io::ErrorKind::UnexpectedEof) });
    }
    if b.last() == Some(&b'\r') {
        b.pop();
    }
    Ok(String::from_utf8_lossy(&b).into_owned())
}

async fn chunks(conn: &mut BufReader<TcpStream>, max: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let l = line(conn, &mut 1024).await?;
        let n = l.split(';').next().unwrap_or_default().trim();
        let n = usize::from_str_radix(n, 16).map_err(|_| Error::Bad("chunked"))?;
        if n == 0 {
            // 後面可能還有標頭，用不到；一問一答就關，不必讀完
            return Ok(out);
        }
        if n > max - out.len() {
            return Err(Error::TooBig);
        }
        let at = out.len();
        out.resize(at + n, 0);
        conn.read_exact(&mut out[at..]).await?;
        line(conn, &mut 16).await?;
    }
}

/// 主機名稱或 IP 換成位址；只要 IPv4
pub async fn lookup(host: &str) -> Result<Ipv4Addr> {
    if let Ok(ip) = host.parse() {
        return Ok(ip);
    }
    let found = tokio::net::lookup_host((host, 0)).await?;
    found
        .filter_map(|a| match a {
            SocketAddr::V4(a) => Some(*a.ip()),
            SocketAddr::V6(_) => None,
        })
        .next()
        .ok_or(Error::Net(std::io::ErrorKind::NotFound))
}
