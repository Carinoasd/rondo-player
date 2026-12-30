//! 一鍵開啟外出聽歌，對著假的 Tailscale 走完整個流程。假的程式會記下每一個指令。
#![cfg(unix)]
mod common;

use rondo_core::server::{App, Config};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NAME: &str = "pc.tail1234.ts.net";
/// 照 Tailscale 的做法：沒有同意過就印出網址一直等，同意後自己接著設定。
const SCRIPT: &str = r#"#!/bin/sh
cd "$(dirname "$0")"
echo "$*" >> log
case "$*" in
"status --json") cat status ;;
"serve status --json") cat serve ;;
"serve --bg --https="*)
  if [ -f refuse ]; then echo "error: access denied" >&2; exit 1; fi
  if [ ! -f agreed ]; then
    printf '\nServe is not enabled on your tailnet.\nTo enable, visit:\n\n         https://login.tailscale.com/f/serve?node=abc\n\n'
    [ -f nowait ] && exit 0
    while [ ! -f agreed ]; do sleep 0.1; done
  fi
  p=${3#--https=}
  printf '{"TCP":{"%s":{"HTTPS":true}},"Web":{"pc.tail1234.ts.net:%s":{"Handlers":{"/":{"Proxy":"%s"}}}}}' $p $p "$5" > serve ;;
"serve --https="*" off") echo '{}' > serve ;;
*) exit 1 ;;
esac
"#;

async fn send(port: u16, path: &str, b: Option<Value>) -> Value {
    let (how, body) = (if b.is_some() { "POST" } else { "GET" }, b.map(|b| b.to_string()).unwrap_or_default());
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("{how} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut all = String::new();
    s.read_to_string(&mut all).await.unwrap();
    serde_json::from_str(all.split_once("\r\n\r\n").unwrap().1).unwrap_or_else(|_| panic!("{all}"))
}

async fn ask(port: u16, on: Option<bool>) -> Value {
    send(port, "/api/remote/away", on.map(|on| json!({"on": on}))).await
}

async fn until(port: u16, what: &str, f: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..150 {
        let v = ask(port, None).await;
        if f(&v) {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("等不到{what}：{}", ask(port, None).await)
}

fn put(dir: &Path, name: &str, text: impl ToString) {
    // 先寫好再換上去，假的程式才不會讀到一半
    std::fs::write(dir.join("new"), text.to_string()).unwrap();
    std::fs::rename(dir.join("new"), dir.join(name)).unwrap();
}

#[tokio::test]
async fn one_press_sets_everything_up() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("tailscale");
    let _ = rondo_core::away::FAKE.set(fake.clone());
    let Some(mpv) = common::mpv() else { return };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = App::start(Config { data: tmp.path().join("data"), mpv, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 }, port).await.unwrap();
    let me = app.clone();
    let task = tokio::spawn(async move { me.run(listener).await });
    let d = tmp.path();
    let log = || std::fs::read_to_string(d.join("log")).unwrap_or_default().lines().filter(|l| !l.ends_with("status --json")).map(str::to_string).collect::<Vec<_>>();
    let last = |v: &Value| v["steps"].as_array().unwrap().last().unwrap().clone();
    let host = || async move { send(port, "/api/remote", None).await["host"].clone() };

    // 沒安裝時按了就等，裝好、登入之後自己往下走
    let to = send(port, "/api/remote", Some(json!({"on": true}))).await["port"].clone();
    let v = ask(port, Some(true)).await;
    assert_eq!((&v["busy"], &v["on"], &last(&v)["text"]), (&json!(true), &json!(false), &json!("沒有安裝")));
    put(d, "serve", "{}");
    put(d, "status", json!({"BackendState": "NeedsLogin", "AuthURL": "https://login.tailscale.com/a/xyz"}));
    std::fs::write(&fake, SCRIPT).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let v = until(port, "登入", |v| last(v)["text"] == "沒有登入").await;
    assert_eq!(last(&v)["act"], json!({"open": "https://login.tailscale.com/a/xyz"}));
    assert!(log().is_empty(), "登入前什麼都不改");
    let up = |cert: bool| json!({"BackendState": "Running", "Self": {"DNSName": format!("{NAME}."), "Online": true}, "CertDomains": if cert { json!([NAME]) } else { Value::Null }});
    put(d, "status", up(false));
    // 還沒同意 HTTPS：給得出 Tailscale 的網址
    let v = until(port, "同意的網址", |v| last(v)["text"] == "等待同意").await;
    assert_eq!(last(&v)["act"], json!({"open": "https://login.tailscale.com/f/serve?node=abc"}));
    assert_eq!(host().await, Value::Null, "還沒設定好之前不收");
    put(d, "status", up(true));
    put(d, "agreed", "");
    let v = until(port, "完成", |v| v["busy"] == false).await;
    assert_eq!((&v["on"], &v["error"], host().await), (&json!(true), &Value::Null, json!(NAME)));
    assert_eq!(log(), [format!("serve --bg --https=443 --set-path=/ http://127.0.0.1:{to}")], "只設定一次");
    // 再按一次不會重做
    ask(port, Some(true)).await;
    until(port, "沒事可做", |v| v["busy"] == false).await;
    assert_eq!(log().len(), 1);

    // 關閉：拿掉自己的，主機名也清掉
    let v = ask(port, Some(false)).await;
    assert_eq!((&v["on"], host().await, log()[1].as_str()), (&json!(false), Value::Null, "serve --https=443 --set-path=/ off"));
    ask(port, Some(false)).await;
    assert_eq!(log().len(), 2, "沒有東西可拿時不執行");

    // 443 是別人的：不碰，關閉時也不碰
    let other = json!({"TCP": {"443": {"HTTPS": true}}, "Web": {format!("{NAME}:443"): {"Handlers": {"/": {"Proxy": "http://127.0.0.1:3000"}}}}});
    put(d, "serve", &other);
    ask(port, Some(false)).await;
    assert_eq!(log().len(), 2);
    ask(port, Some(true)).await;
    until(port, "完成", |v| v["busy"] == false).await;
    assert_eq!((log()[2].as_str(), host().await), (format!("serve --bg --https=8443 --set-path=/ http://127.0.0.1:{to}").as_str(), json!(format!("{NAME}:8443"))));
    ask(port, Some(false)).await;

    // 公開到網際網路的不收
    put(d, "serve", json!({"Web": {format!("{NAME}:443"): {"Handlers": {"/": {"Proxy": format!("http://127.0.0.1:{to}")}}}}, "AllowFunnel": {format!("{NAME}:443"): true}}));
    let n = log().len();
    ask(port, Some(true)).await;
    let v = until(port, "拒絕", |v| v["busy"] == false).await;
    assert_eq!((v["error"].as_str().unwrap(), host().await, log().len()), ("公開到網際網路了，請先關閉", Value::Null, n));

    // Tailscale 不肯：說得出原因，不會一直試
    put(d, "serve", "{}");
    put(d, "refuse", "");
    ask(port, Some(true)).await;
    let v = until(port, "失敗", |v| v["busy"] == false).await;
    assert_eq!((v["error"].as_str().unwrap(), log().len()), ("Tailscale：error: access denied", n + 1));

    // 等同意時按取消：停下來，之後同意了也不會自己設定
    for f in ["refuse", "agreed"] {
        std::fs::remove_file(d.join(f)).unwrap();
    }
    put(d, "status", up(false));
    ask(port, Some(true)).await;
    until(port, "同意的網址", |v| last(v)["text"] == "等待同意").await;
    let v = ask(port, Some(false)).await;
    assert_eq!((&v["busy"], &v["error"]), (&json!(false), &Value::Null));
    put(d, "agreed", "");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!((std::fs::read_to_string(d.join("serve")).unwrap().as_str(), host().await), ("{}", Value::Null));
    app.quit();
    task.await.unwrap().unwrap();
}
