//! 在外面連回家：讀 Tailscale 的狀態說清楚差哪一步；使用者按了「開啟外出聽歌」才替他設定轉送。
//!
//! 只會設定或拿掉「本機的 Rondo」這一項，別的程式用著的位置不碰，也不公開到網際網路。
//! 登入、同意開啟 HTTPS 都由使用者自己在 Tailscale 做；不開對外的連接埠，也不動路由器。
use crate::server::{self as srv, App};
use axum::body::Bytes;
use axum::extract::State;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

/// 測試時換成假的 Tailscale。
#[doc(hidden)]
pub static FAKE: OnceLock<PathBuf> = OnceLock::new();

/// Mac 版的指令在 App 裡。
const APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

/// 找得到的 Tailscale；沒有安裝就沒有。
fn exe() -> Option<PathBuf> {
    if let Some(p) = FAKE.get() {
        return Some(p.clone()).filter(|p| p.is_file());
    }
    let all: &[&str] = if cfg!(windows) {
        &[r"C:\Program Files\Tailscale\tailscale.exe"]
    } else if cfg!(target_os = "macos") {
        &[APP, "/usr/local/bin/tailscale", "/opt/homebrew/bin/tailscale"]
    } else {
        &["/usr/bin/tailscale"]
    };
    all.iter().map(PathBuf::from).find(|p| p.is_file())
}

fn command(args: &[&str]) -> Option<tokio::process::Command> {
    let mut c = tokio::process::Command::new(exe()?);
    c.args(args).stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    #[cfg(target_os = "macos")]
    c.env("TAILSCALE_BE_CLI", "1"); // 沒有這個會打開它的視窗
    Some(c)
}

/// 讀一次狀態。只有 `status` 和 `serve status` 兩種問法，都不會更改設定。
async fn read(args: &[&str]) -> Option<Value> {
    let mut c = command(args)?;
    let out = tokio::time::timeout(Duration::from_secs(3), c.output()).await.ok()?.ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

pub(crate) async fn status() -> Option<Value> {
    read(&["status", "--json"]).await
}

/// 轉送的一項：對外的名稱與連接埠，轉到本機哪個連接埠（不是本機就沒有），有沒有公開到網際網路。
#[derive(Debug, PartialEq)]
struct Way {
    out: u16,
    to: Option<u16>,
    open: bool,
}

/// `http://127.0.0.1:7475`、`localhost:7475`、`7475` 都是本機的 7475。
fn target(proxy: &str) -> Option<u16> {
    let t = proxy.strip_prefix("http://").unwrap_or(proxy);
    let t = t.strip_suffix('/').unwrap_or(t);
    let (host, port) = t.rsplit_once(':').unwrap_or(("", t));
    ["", "127.0.0.1", "localhost"].contains(&host).then(|| port.parse().ok())?
}

/// 這台電腦的名稱底下，根目錄轉到哪裡。沒有加 `--bg` 的放在 `Foreground` 裡。
fn ways(serve: &Value, name: &str) -> Vec<Way> {
    let more = serve["Foreground"].as_object().into_iter().flat_map(|m| m.values());
    std::iter::once(serve).chain(more).flat_map(|s| s["Web"].as_object().into_iter().flatten().filter_map(|(at, w)| {
        let (host, port) = at.rsplit_once(':')?;
        let root = w["Handlers"].get("/").filter(|_| host.eq_ignore_ascii_case(name))?;
        Some(Way { out: port.parse().ok()?, to: root["Proxy"].as_str().and_then(target), open: s["AllowFunnel"][at] == true })
    })).collect()
}

/// 可以放 Rondo 的對外連接埠：沒有人用，或原本就是 Rondo 的。別的程式的不能蓋掉，公開到網際網路的也不能用。
fn free(serve: &Value, name: &str, ours: impl Fn(u16) -> bool) -> u16 {
    let ok = |s: &Value, p: u16| {
        let at = format!("{name}:{p}");
        let same = |m: &Value| m.as_object().into_iter().flatten().filter(|(k, _)| k.eq_ignore_ascii_case(&at)).map(|(_, v)| v.clone()).collect::<Vec<_>>();
        let tcp = &s["TCP"][p.to_string()];
        (tcp.is_null() || tcp["HTTPS"] == true)
            && !same(&s["AllowFunnel"]).contains(&json!(true))
            && same(&s["Web"]).iter().flat_map(|w| w["Handlers"].as_object().into_iter().flatten()).all(|(path, h)| path == "/" && h["Proxy"].as_str().and_then(target).is_some_and(&ours))
    };
    let all: Vec<&Value> = std::iter::once(serve).chain(serve["Foreground"].as_object().into_iter().flat_map(|m| m.values())).collect();
    [443, 8443].into_iter().chain(10443..10500).find(|p| all.iter().all(|s| ok(s, *p))).unwrap_or(10500)
}

/// 檢查需要的東西；和讀取分開，才測得到每一種情形。
struct Seen<'a> {
    installed: bool,
    status: Option<&'a Value>,
    serve: Option<&'a Value>,
    port: u16,
    /// Rondo 會用到的連接埠；轉到這裡的是以前設定的 Rondo
    own: std::ops::Range<u32>,
    host: Option<&'a str>,
    /// 上次有手機經過 HTTPS 連進來的時間
    through: Option<f64>,
}

/// 這台電腦在 Tailscale 裡的完整名稱。
fn name(status: Option<&Value>) -> String {
    status.and_then(|v| v["Self"]["DNSName"].as_str()).unwrap_or_default().trim_end_matches('.').to_ascii_lowercase()
}

fn step(what: &str, ok: impl Into<Value>, text: impl Into<String>, act: Value) -> Value {
    json!({"what": what, "ok": ok.into(), "text": text.into(), "act": act})
}

/// 逐項檢查，停在第一個還沒好的；後面的要等它好了才知道。
fn look(s: &Seen) -> Vec<Value> {
    let (none, mut out) = (Value::Null, vec![]);
    let open = |url: &str| json!({"open": url});
    let run = |cmd: String| json!({"run": cmd});
    if s.port == 0 {
        return vec![step("連接埠", false, "沒有開啟", none)];
    }
    out.push(step("連接埠", true, s.port.to_string(), Value::Null));
    if !s.installed {
        out.push(step("Tailscale", false, "沒有安裝", open("https://tailscale.com/download")));
        return out;
    }
    let state = s.status.and_then(|v| v["BackendState"].as_str());
    let bad = match state {
        Some("Running") if s.status.is_some_and(|v| v["Self"]["Online"] == false) => Some("連不到網路"),
        Some("Running") => None,
        Some("Stopped") => Some("沒有連線"),
        Some("NeedsMachineAuth") => Some("等待核准"),
        Some("Starting") => Some("正在連線"),
        Some(_) => Some("沒有登入"),
        None => Some("沒有回應"),
    };
    if let Some(why) = bad {
        // 還沒登入時 Tailscale 會給登入的網址
        let login = s.status.and_then(|v| v["AuthURL"].as_str()).and_then(page).filter(|_| state == Some("NeedsLogin"));
        out.push(step("Tailscale", false, why, login.map_or(none, open)));
        return out;
    }
    out.push(step("Tailscale", true, "已連線", Value::Null));
    let name = name(s.status);
    let cert = s.status.and_then(|v| v["CertDomains"].as_array()).is_some_and(|l| l.iter().any(|d| d.as_str().is_some_and(|d| d.eq_ignore_ascii_case(&name))));
    if name.is_empty() || !cert {
        out.push(step("HTTPS", false, "沒有開啟", open("https://login.tailscale.com/admin/dns")));
        return out;
    }
    out.push(step("HTTPS", true, name.clone(), Value::Null));
    let Some(serve) = s.serve else {
        out.push(step("轉送", Value::Null, "看不到設定", run("tailscale serve status".into())));
        return out;
    };
    let all = ways(serve, &name);
    let Some(way) = all.iter().find(|w| w.to == Some(s.port)) else {
        let ours = |t: u16| s.own.contains(&u32::from(t));
        let free = free(serve, &name, ours);
        let text = match all.iter().find(|w| w.to.is_some_and(ours)) { Some(w) => format!("轉到連接埠 {}，不是 {}", w.to.unwrap_or(0), s.port), None => "沒有設定".into() };
        let at = if free == 443 { String::new() } else { format!("--https={free} ") };
        out.push(step("轉送", false, text, run(format!("tailscale serve --bg {at}http://127.0.0.1:{}", s.port))));
        return out;
    };
    if way.open {
        out.push(step("轉送", false, "公開到網際網路了", run(format!("tailscale funnel --https={} off", way.out))));
        return out;
    }
    out.push(step("轉送", true, format!("連接埠 {}", s.port), Value::Null));
    let host = if way.out == 443 { name } else { format!("{name}:{}", way.out) };
    if s.host != Some(&host) {
        out.push(step("主機名", false, host.clone(), json!({"host": host})));
        return out;
    }
    out.push(step("主機名", true, host, Value::Null));
    out.push(match s.through {
        Some(at) => json!({"what": "手機", "ok": true, "at": at, "text": "連過", "act": null}),
        None => step("手機", Value::Null, "還沒有連過", Value::Null),
    });
    out
}

// ---------- 一鍵開啟 ----------

/// 只開 Tailscale 自己的網頁。
fn page(text: &str) -> Option<&str> {
    text.split_whitespace().find(|w| w.starts_with("https://login.tailscale.com/"))
}

/// 等使用者登入、按同意，最多這麼久。
const PATIENCE: Duration = Duration::from_secs(15 * 60);
const TOOK_TOO_LONG: &str = "等太久了，請再按一次";

#[derive(Default)]
struct Going {
    task: Option<tokio::task::JoinHandle<()>>,
    busy: bool,
    /// 要使用者自己按同意的網頁
    url: Option<String>,
    error: Option<String>,
}

/// 正在進行的設定；同時只有一個。
#[derive(Default)]
pub struct Job {
    s: Mutex<Going>,
    one: tokio::sync::Mutex<()>,
}

impl Job {
    fn now(&self) -> MutexGuard<'_, Going> {
        self.s.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 停下正在做的，連同還在等的指令。
    async fn stop(&self) {
        let task = std::mem::take(&mut *self.now()).task;
        if let Some(t) = task {
            t.abort();
            let _ = t.await;
        }
    }
}

struct Now {
    steps: Vec<Value>,
    status: Option<Value>,
    serve: Option<Value>,
    port: u16,
    own: std::ops::Range<u32>,
}

impl Now {
    async fn read(app: &App) -> Self {
        let (status, serve) = tokio::join!(status(), read(&["serve", "status", "--json"]));
        let (port, first, host, through) = app.remote.facts();
        let own = u32::from(first)..u32::from(first) + 10;
        let mut steps = look(&Seen { installed: exe().is_some(), status: status.as_ref(), serve: serve.as_ref(), port, own: own.clone(), host: host.as_deref(), through });
        // 只有 App 的話，終端機找不到 `tailscale`，給人複製的要寫完整的位置
        if exe().is_some_and(|p| p == Path::new(APP)) {
            for s in &mut steps {
                if let Some(rest) = s["act"]["run"].as_str().and_then(|r| r.strip_prefix("tailscale ")) {
                    s["act"]["run"] = json!(format!("{APP} {rest}"));
                }
            }
        }
        Self { steps, status, serve, port, own }
    }

    /// 還沒好的那一項；手機連過沒有不算。
    fn next(&self) -> Option<&Value> {
        self.steps.last().filter(|s| s["ok"] != true && s["what"] != "手機")
    }
}

/// 把 Rondo 放上去，或拿下來。只動 `/` 這一個位置；`https` 是自己網路裡的連接埠，不是公開的。
async fn change(app: &App, out: u16, port: Option<u16>) -> Result<(), String> {
    let (at, to) = (format!("--https={out}"), port.map_or("off".into(), |p| format!("http://127.0.0.1:{p}")));
    let mut args = vec!["serve", &at, "--set-path=/", &to];
    if port.is_some() {
        args.insert(1, "--bg");
    }
    let mut child = command(&args).ok_or("沒有安裝 Tailscale")?.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let (Some(said), Some(wrong)) = (child.stdout.take(), child.stderr.take()) else { return Err("沒有回應".into()) };
    // 還沒同意開啟 HTTPS 時會印出網址，然後可能一直等到使用者按完，再自己接著設定
    let listen = async {
        let mut lines = BufReader::new(said.take(64 << 10)).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if let Some(u) = page(&l) {
                app.away.now().url = Some(u.into());
            }
        }
    };
    let mut err = Vec::new();
    let mut wrong = wrong.take(64 << 10);
    let (_, _, code) = tokio::join!(listen, wrong.read_to_end(&mut err), child.wait());
    if code.map_err(|e| e.to_string())?.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&err);
    let line = err.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("沒有接受設定");
    Err(format!("Tailscale：{}", line.chars().take(200).collect::<String>()))
}

/// 一步一步往下做；要使用者自己做的，等他做完再接著。
async fn go(app: &Arc<App>) -> Result<(), String> {
    let (mut asked, mut tries) = (false, 0);
    loop {
        let now = Now::read(app).await;
        let Some(next) = now.next() else { return Ok(()) };
        match next["what"].as_str() {
            Some("Tailscale") => {}
            Some("主機名") => {
                let Some(host) = next["act"]["host"].as_str() else { return Err("主機名不正確".into()) };
                app.remote.host(app, Some(host.into())).await?;
                continue;
            }
            // 同意之前看不到憑證，直接請 Tailscale 設定，它會給同意的網址
            Some("HTTPS") if asked => {}
            Some(what @ ("HTTPS" | "轉送")) => {
                let name = name(now.status.as_ref());
                let Some(serve) = now.serve.as_ref().filter(|_| !name.is_empty()) else { return Err("看不到 Tailscale 的設定".into()) };
                if ways(serve, &name).iter().any(|w| w.to == Some(now.port) && w.open) {
                    return Err("公開到網際網路了，請先關閉".into());
                }
                if what == "轉送" {
                    tries += 1;
                    if tries > 2 {
                        return Err("Tailscale 沒有接受設定".into());
                    }
                }
                asked = true;
                let out = free(serve, &name, |t| now.own.contains(&u32::from(t)));
                change(app, out, Some(now.port)).await?;
            }
            _ => return Err(next["text"].as_str().unwrap_or("沒有開啟").into()),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn view(app: &App) -> Value {
    let mut now = Now::read(app).await;
    let on = now.next().is_none();
    let s = app.away.now();
    if let (Some(url), Some(last)) = (s.url.as_ref().filter(|_| s.busy), now.steps.last_mut().filter(|l| l["what"] == "HTTPS" || l["what"] == "轉送")) {
        (last["text"], last["act"]) = (json!("等待同意"), json!({"open": url}));
    }
    json!({"steps": now.steps, "on": on, "busy": s.busy, "error": s.error})
}

pub async fn check(State(app): State<Arc<App>>) -> srv::Reply {
    srv::ok(view(&app).await)
}

/// 開啟或關閉外出聽歌。設定到一半時關閉，就只是停下來。
pub async fn switch(State(app): State<Arc<App>>, body: Bytes) -> srv::Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    let on = b["on"].as_bool().ok_or_else(|| srv::bad("on"))?;
    let _one = app.away.one.lock().await;
    let busy = app.away.now().busy;
    if on && !busy {
        app.away.stop().await;
        let me = app.clone();
        let mut s = app.away.now();
        s.busy = true;
        // 工作要等這裡放開鎖才寫得到結果
        s.task = Some(tokio::spawn(async move {
            let end = Instant::now() + PATIENCE;
            let r = tokio::time::timeout_at(end.into(), go(&me)).await.unwrap_or_else(|_| Err(TOOK_TOO_LONG.into()));
            let mut s = me.away.now();
            (s.busy, s.url, s.error) = (false, None, r.err());
        }));
    } else if !on {
        app.away.stop().await;
        if !busy {
            let now = Now::read(&app).await;
            // 先不收，再拿掉轉送；拿不掉時也已經連不進來
            app.remote.host(&app, None).await.map_err(srv::internal)?;
            let name = name(now.status.as_ref());
            for w in now.serve.iter().flat_map(|s| ways(&json!({"Web": s["Web"]}), &name)).filter(|w| now.port > 0 && w.to == Some(now.port)) {
                let r = tokio::time::timeout(Duration::from_secs(10), change(&app, w.out, None)).await.unwrap_or_else(|_| Err("Tailscale 沒有回應".into()));
                if let Err(e) = r {
                    app.away.now().error = Some(e);
                }
            }
        }
    }
    srv::ok(view(&app).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "pc.tail1234.ts.net";

    fn running() -> Value {
        json!({"BackendState": "Running", "Self": {"DNSName": "PC.tail1234.ts.net.", "Online": true}, "CertDomains": [NAME]})
    }

    fn serving(at: &str, to: &str) -> Value {
        json!({"TCP": {"443": {"HTTPS": true}}, "Web": {at: {"Handlers": {"/": {"Proxy": to}}}}})
    }

    /// 最後一項：[項目, 好了沒, 說明, 要做的事]
    fn last(status: Option<Value>, serve: Option<Value>, host: Option<&str>) -> (String, Value, String, Value) {
        let all = look(&Seen { installed: true, status: status.as_ref(), serve: serve.as_ref(), port: 7475, own: 7475..7485, host, through: None });
        assert!(all[..all.len() - 1].iter().all(|s| s["ok"] == true), "停在第一個還沒好的：{all:?}");
        let s = all.last().unwrap();
        (s["what"].as_str().unwrap().into(), s["ok"].clone(), s["text"].as_str().unwrap().into(), s["act"].clone())
    }

    #[test]
    fn says_what_is_missing() {
        let off = Seen { installed: false, status: None, serve: None, port: 7475, own: 7475..7485, host: None, through: None };
        assert_eq!(look(&off).last().unwrap()["text"], "沒有安裝");
        assert_eq!(look(&Seen { port: 0, ..off })[0]["text"], "沒有開啟");
        for (state, text) in [("NoState", "沒有登入"), ("NeedsLogin", "沒有登入"), ("Stopped", "沒有連線"), ("NeedsMachineAuth", "等待核准"), ("Starting", "正在連線")] {
            assert_eq!(last(Some(json!({"BackendState": state})), None, None).2, text);
        }
        assert_eq!(last(None, None, None).2, "沒有回應");
        let mut s = running();
        s["Self"]["Online"] = json!(false);
        assert_eq!(last(Some(s), None, None).2, "連不到網路");
        for cert in [Value::Null, json!([]), json!(["other.ts.net"])] {
            let mut s = running();
            s["CertDomains"] = cert;
            let x = last(Some(s), None, None);
            assert_eq!((x.0.as_str(), x.1), ("HTTPS", json!(false)));
        }
        // 看不到轉送設定，和沒有設定是兩回事
        assert_eq!(last(Some(running()), None, None).1, Value::Null);
    }

    #[test]
    fn finds_the_way_to_rondo() {
        let ok = |serve: Value, host: Option<&str>| last(Some(running()), Some(serve), host);
        for none in [Value::Null, json!({}), serving("other.ts.net:443", "http://127.0.0.1:7475")] {
            assert_eq!(ok(none, None).3, json!({"run": "tailscale serve --bg http://127.0.0.1:7475"}));
        }
        for to in ["http://127.0.0.1:7475", "http://localhost:7475/", "localhost:7475", "7475"] {
            assert_eq!(ok(serving(&format!("{NAME}:443"), to), None).3, json!({"host": NAME}), "{to}");
            assert_eq!(ok(serving(&format!("{NAME}:443"), to), Some(NAME)).2, "還沒有連過", "{to}");
            // 沒有加 --bg 的
            assert_eq!(ok(json!({"Foreground": {"x": serving(&format!("{NAME}:443"), to)}}), Some(NAME)).0, "手機");
        }
        assert_eq!(ok(serving(&format!("{NAME}:8443"), "7475"), None).3, json!({"host": format!("{NAME}:8443")}));
        // 以前的連接埠：換掉就好
        let old = ok(serving(&format!("{NAME}:443"), "http://127.0.0.1:7476"), Some(NAME));
        assert_eq!((old.2.as_str(), old.3), ("轉到連接埠 7476，不是 7475", json!({"run": "tailscale serve --bg http://127.0.0.1:7475"})));
        // 別的程式在用：不能蓋掉
        for other in ["http://127.0.0.1:3000", "http://192.168.1.9:7475", "https+insecure://127.0.0.1:7475"] {
            assert_eq!(ok(serving(&format!("{NAME}:443"), other), None).3, json!({"run": "tailscale serve --bg --https=8443 http://127.0.0.1:7475"}), "{other}");
        }
    }

    #[test]
    fn public_is_never_fine() {
        let mut s = serving(&format!("{NAME}:443"), "7475");
        s["AllowFunnel"] = json!({format!("{NAME}:443"): true});
        let x = last(Some(running()), Some(s), Some(NAME));
        assert_eq!((x.1, x.3), (json!(false), json!({"run": "tailscale funnel --https=443 off"})));
    }

    /// 用著的位置不能蓋掉，不管是哪一種用法。
    #[test]
    fn never_takes_a_used_place() {
        let at = |v: Value| free(&v, NAME, |t| (7475..7485).contains(&t));
        let web = |h: Value| json!({"TCP": {"443": {"HTTPS": true}}, "Web": {"PC.tail1234.ts.net:443": {"Handlers": h}}});
        assert_eq!(at(Value::Null), 443);
        assert_eq!(at(web(json!({"/": {"Proxy": "http://127.0.0.1:7480"}}))), 443, "以前的 Rondo");
        for used in [web(json!({"/": {"Path": "/home"}})), web(json!({"/": {"Text": "嗨"}})), web(json!({"/api": {"Proxy": "7475"}})), web(json!({"/": {"Proxy": "7475"}, "/x": {"Proxy": "3000"}})),
                     json!({"TCP": {"443": {"TCPForward": "127.0.0.1:22"}}}), json!({"TCP": {"443": {"HTTP": true}}}), json!({"AllowFunnel": {format!("{NAME}:443"): true}}), json!({"Foreground": {"x": web(json!({"/": {"Proxy": "3000"}}))}})] {
            assert_eq!(at(used.clone()), 8443, "{used}");
        }
    }

    #[test]
    fn only_opens_tailscale_pages() {
        assert_eq!(page("         https://login.tailscale.com/f/serve?node=abc"), Some("https://login.tailscale.com/f/serve?node=abc"));
        for bad in ["https://login.tailscale.com.evil.com/", "http://login.tailscale.com/x", "javascript:https://login.tailscale.com/", ""] {
            assert_eq!(page(bad), None, "{bad}");
        }
    }

    /// 檢查時只准有唯讀的兩種問法；會改設定的只有 `change` 一處，而且絕不公開到網際網路。
    #[test]
    fn only_change_changes() {
        let all = include_str!("away.rs").replace("\r\n", "\n"); // Windows 取出的原始碼可能是 CRLF
        let src = all.split("#[cfg(test)]\nmod tests").next().unwrap();
        let asked: Vec<&str> = src.split("read(&[").skip(1).map(|s| s.split(']').next().unwrap()).collect();
        assert_eq!(asked, [r#""status", "--json""#, r#""serve", "status", "--json""#]);
        assert_eq!((src.matches("Command::new").count(), src.matches("command(").count()), (1, 3));
        let change = src.split("async fn change").nth(1).unwrap().split("\n}").next().unwrap();
        assert!(!change.contains("funnel"));
    }
}
