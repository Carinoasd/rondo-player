//! 測試共用：真的啟動一個伺服器，用原始的 HTTP 連線操作。
use rondo_core::server::{App, Config};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

pub struct Rig {
    pub app: Arc<App>,
    pub port: u16,
    pub task: JoinHandle<Result<(), String>>,
}

impl Rig {
    pub async fn new(data: &Path, idle_exit: Option<Duration>) -> Option<Self> {
        let mpv = crate::common::mpv()?;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = App::start(Config { data: data.into(), mpv, null_audio: true, idle_exit, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
        let me = app.clone();
        Some(Self { app, port, task: tokio::spawn(async move { me.run(listener).await }) })
    }

    pub async fn raw(&self, request: &str, body: &[u8]) -> (u16, String, Vec<u8>) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        s.write_all(request.replace('\n', "\r\n").as_bytes()).await.unwrap();
        s.write_all(body).await.unwrap();
        let mut all = Vec::new();
        timeout(Duration::from_secs(20), s.read_to_end(&mut all)).await.unwrap().unwrap();
        let cut = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&all[..cut]).to_lowercase();
        (head[9..12].parse().unwrap(), head, all[cut + 4..].to_vec())
    }

    pub async fn get(&self, path: &str) -> (u16, String, Vec<u8>) {
        self.raw(&format!("GET {path} HTTP/1.1\nHost: 127.0.0.1:{}\nConnection: close\n\n", self.port), b"").await
    }

    pub async fn json(&self, path: &str) -> Value {
        let (code, _, body) = self.get(path).await;
        assert_eq!(code, 200, "{path}");
        serde_json::from_slice(&body).unwrap()
    }

    pub async fn post(&self, path: &str, body: &str) -> (u16, Value) {
        let head = format!("POST {path} HTTP/1.1\nHost: localhost:{}\nOrigin: http://localhost:{}\nContent-Type: application/json; charset=utf-8\nContent-Length: {}\nConnection: close\n\n",
                           self.port, self.port, body.len());
        let (code, _, body) = self.raw(&head, body.as_bytes()).await;
        (code, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    #[allow(dead_code)]
    pub async fn ws(&self) -> TcpStream {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        s.write_all(format!("GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{0}\r\nOrigin: http://127.0.0.1:{0}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n", self.port).as_bytes()).await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(s.read_u8().await.unwrap());
        }
        assert!(head.starts_with(b"HTTP/1.1 101"));
        s
    }

    pub async fn stop(self) {
        self.app.quit();
        self.task.await.unwrap().unwrap();
    }
}

pub async fn until(what: &str, f: impl AsyncFn() -> bool) {
    within(20, what, f).await;
}

pub async fn within(secs: u64, what: &str, f: impl AsyncFn() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !f().await {
        assert!(Instant::now() < end, "等不到「{what}」");
        sleep(Duration::from_millis(20)).await;
    }
}
