//! 給使用的人看的網頁，只在這台電腦自己開得到（127.0.0.1、網址帶亂數）。
//!
//! 流程那邊用 [`Ui`]：`say` 說現在在做什麼、`ask` 問一題等他按。網頁每半秒來問一次現在的樣子。

use crate::http::{reply, Ask, Conn};
use crate::text::T;
use serde_json::{json, Value};
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};

const HTML: &str = include_str!("../web/index.html");
/// 一首歌最多多大（DSD256 的長曲子約 1 GB）
const BIG: u64 = 2 << 30;
const FEW: usize = 8;

/// 按鈕：代號與上面的字
pub type Button = (&'static str, T);

struct Question {
    id: u32,
    key: &'static str,
    text: T,
    buttons: Vec<(String, T)>,
    /// 要不要打字、要不要拖檔案進來
    input: bool,
    files: bool,
    to: oneshot::Sender<(String, String)>,
}

/// 拖進來的一首，只留副檔名
#[derive(Clone, Debug)]
pub struct Song {
    pub ext: String,
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Default)]
struct State {
    steps: Vec<T>,
    step: usize,
    say: T,
    ask: Option<Question>,
    last: u32,
    songs: Vec<Song>,
    report: Option<T>,
    /// 報告出來了，或還原完了
    over: bool,
    /// 網頁上次來問是什麼時候；關掉時會說一聲
    seen: Option<Instant>,
    bye: Option<Instant>,
}

struct Shared {
    state: Mutex<State>,
    stop: watch::Sender<bool>,
    quit: watch::Sender<bool>,
    dir: PathBuf,
}

#[derive(Clone)]
pub struct Ui(Arc<Shared>);

/// 拖進來的歌複製到暫存資料夾，結束就刪
impl Drop for Shared {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Ui {
    pub fn new(steps: Vec<T>) -> Ui {
        let tag: String = std::iter::repeat_with(fastrand::alphanumeric).take(8).collect();
        Ui(Arc::new(Shared {
            state: Mutex::new(State { steps, ..State::default() }),
            stop: watch::channel(false).0,
            quit: watch::channel(false).0,
            dir: std::env::temp_dir().join(format!("rondo-check-{tag}")),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn step(&self, i: usize) {
        self.lock().step = i;
    }

    pub fn say(&self, what: T) {
        self.lock().say = what;
    }

    /// 問一題，等他按。回傳按鈕的代號
    pub async fn ask(&self, key: &'static str, text: T, buttons: &[Button]) -> String {
        let all = buttons.iter().map(|(k, t)| ((*k).to_owned(), t.clone())).collect();
        self.put(key, text, all, false, false).await.0
    }

    pub async fn choose(&self, key: &'static str, text: T, buttons: Vec<(String, T)>) -> String {
        self.put(key, text, buttons, false, false).await.0
    }

    /// 可以打字的
    pub async fn write(&self, key: &'static str, text: T, buttons: &[Button]) -> (String, String) {
        let all = buttons.iter().map(|(k, t)| ((*k).to_owned(), t.clone())).collect();
        self.put(key, text, all, true, false).await
    }

    /// 可以拖歌進來的
    pub async fn songs(&self, key: &'static str, text: T, buttons: &[Button]) -> (String, Vec<Song>) {
        let all = buttons.iter().map(|(k, t)| ((*k).to_owned(), t.clone())).collect();
        let (said, _) = self.put(key, text, all, false, true).await;
        (said, self.lock().songs.clone())
    }

    async fn put(&self, key: &'static str, text: T, buttons: Vec<(String, T)>, input: bool, files: bool) -> (String, String) {
        let (to, answer) = oneshot::channel();
        {
            let mut s = self.lock();
            s.last += 1;
            s.ask = Some(Question { id: s.last, key, text, buttons, input, files, to });
        }
        match answer.await {
            Ok(a) => a,
            // 不會走到：問題只有在回答時才會放手
            Err(_) => std::future::pending().await,
        }
    }

    /// 停下來時，把還在問的收掉
    pub fn clear(&self) {
        self.lock().ask = None;
    }

    pub fn finish(&self, report: T) {
        let mut s = self.lock();
        s.report = Some(report);
        s.over = true;
        s.ask = None;
    }

    pub fn stop(&self) {
        self.0.stop.send_replace(true);
    }

    /// 等到有人按了停止、關掉網頁或結束程式
    pub async fn stopped(&self) {
        let _ = self.0.stop.subscribe().wait_for(|s| *s).await;
    }

    /// 看完報告，可以關掉了
    pub fn quit(&self) {
        self.0.quit.send_replace(true);
    }

    pub async fn closed(&self) {
        let _ = self.0.quit.subscribe().wait_for(|s| *s).await;
    }

    /// 網頁不見了：說過再見十秒後沒有回來（重新整理會回來），或三分鐘都沒消息。
    /// 分頁在背景時瀏覽器可能一分鐘才讓它跑一次，所以不能太急
    pub async fn watch(&self) {
        let start = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let s = self.lock();
            let seen = s.seen.unwrap_or(start);
            if s.bye.is_some_and(|b| b > seen && b.elapsed() > Duration::from_secs(10)) || seen.elapsed() > Duration::from_secs(180) {
                return;
            }
        }
    }

    fn view(&self) -> Value {
        let mut s = self.lock();
        s.seen = Some(Instant::now());
        json!({
            "steps": s.steps, "step": s.step, "say": s.say, "over": s.over, "report": s.report,
            "stopping": *self.0.stop.borrow(),
            "ask": s.ask.as_ref().map(|q| json!({
                "id": q.id, "key": q.key, "text": q.text, "input": q.input, "files": q.files,
                "buttons": q.buttons.iter().map(|(k, t)| json!({"key": k, "text": t})).collect::<Vec<_>>(),
            })),
            // 只說是哪一種、多大，不說檔名
            "songs": s.songs.iter().map(|f| json!({"ext": f.ext, "mb": f.size.div_ceil(1 << 20)})).collect::<Vec<_>>(),
        })
    }

    fn answer(&self, b: &[u8]) -> bool {
        let Ok(v) = serde_json::from_slice::<Value>(b) else { return false };
        let mut s = self.lock();
        let said = v["key"].as_str().unwrap_or_default();
        let fits = s.ask.as_ref().is_some_and(|q| v["id"].as_u64() == Some(q.id as u64) && q.buttons.iter().any(|(k, _)| k == said));
        if fits {
            if let Some(q) = s.ask.take() {
                let _ = q.to.send((said.to_owned(), v["text"].as_str().unwrap_or_default().to_owned()));
            }
        }
        fits
    }

    async fn upload(&self, ask: &Ask, conn: &mut Conn) -> io::Result<bool> {
        let ext: String = ask.arg("ext").chars().filter(char::is_ascii_alphanumeric).take(5).collect::<String>().to_lowercase();
        let n = {
            let s = self.lock();
            if ask.length() == 0 || ask.length() > BIG || s.songs.len() >= FEW || crate::run::mimes(&ext).is_empty() || !s.ask.as_ref().is_some_and(|q| q.files) {
                return Ok(false);
            }
            s.songs.len()
        };
        tokio::fs::create_dir_all(&self.0.dir).await?;
        let path = self.0.dir.join(format!("{n}-{}.{ext}", fastrand::u32(..)));
        let mut f = tokio::fs::File::create(&path).await?;
        let size = tokio::io::copy(&mut conn.take(ask.length()), &mut f).await?;
        f.flush().await?;
        if size != ask.length() {
            let _ = tokio::fs::remove_file(&path).await;
            return Ok(false);
        }
        self.lock().songs.push(Song { ext, path, size });
        Ok(true)
    }

    async fn serve(&self, mut conn: Conn, root: &str, port: u16) -> Option<()> {
        let ask = Ask::read(&mut conn).await?;
        // 別的網站就算把名字指到這裡，也不知道亂數；主機名稱再擋一次
        let host = ask.header("host").unwrap_or_default();
        let ours = host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}");
        let path = ask.path.strip_prefix(root).filter(|_| ours);
        let json = "Content-Type: application/json\r\nCache-Control: no-store\r\n";
        let html = "Content-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
                    Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'\r\n";
        let c = &mut conn;
        let said = |b: bool| if b { "200 OK" } else { "409 Conflict" };
        let _ = match (ask.method.as_str(), path) {
            ("GET", Some("")) => reply(c, "200 OK", html, HTML.as_bytes()).await,
            ("GET", Some("state")) => reply(c, "200 OK", json, self.view().to_string().as_bytes()).await,
            ("GET", Some("report")) => {
                let lang = usize::from(ask.arg("lang") == "en");
                let text = self.lock().report.as_ref().map(|r| r[lang].clone())?;
                let head = "Content-Type: text/plain; charset=utf-8\r\nContent-Disposition: attachment; filename=\"Rondo-check-report.txt\"\r\n";
                // 開頭的記號讓 Mac 的「文字編輯」認得是 UTF-8，不然中文會變亂碼
                reply(c, "200 OK", head, format!("\u{feff}{text}").as_bytes()).await
            }
            ("POST", Some("answer")) => {
                let b = ask.body(c, 64 * 1024).await?;
                reply(c, said(self.answer(&b)), json, b"{}").await
            }
            ("POST", Some("song")) => {
                let ok = self.upload(&ask, c).await.unwrap_or(false);
                if !ok {
                    // 不收也要讀完：還沒讀就關掉，Windows 會連回答一起丟掉，網頁只看到斷線
                    let (mut rest, mut none) = (c.take(ask.length()), tokio::io::sink());
                    let _ = tokio::time::timeout(Duration::from_secs(10), tokio::io::copy(&mut rest, &mut none)).await;
                }
                reply(c, said(ok), json, b"{}").await
            }
            ("POST", Some("stop")) => {
                self.stop();
                reply(c, "200 OK", json, b"{}").await
            }
            ("POST", Some("bye")) => {
                self.lock().bye = Some(Instant::now());
                reply(c, "200 OK", json, b"{}").await
            }
            ("POST", Some("quit")) => {
                let _ = reply(c, "200 OK", json, b"{}").await;
                self.quit();
                Ok(())
            }
            _ => reply(c, "404 Not Found", "", b"").await,
        };
        Some(())
    }

    /// 開始聽，回傳網址
    pub async fn open(&self, port: u16) -> io::Result<String> {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let port = l.local_addr()?.port();
        let token: String = std::iter::repeat_with(fastrand::alphanumeric).take(24).collect();
        let root = format!("/{token}/");
        let url = format!("http://127.0.0.1:{port}{root}");
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                match l.accept().await {
                    Ok((conn, _)) => {
                        let (me, root) = (me.clone(), root.clone());
                        tokio::spawn(async move { me.serve(BufReader::new(conn), &root, port).await });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        });
        Ok(url)
    }
}
