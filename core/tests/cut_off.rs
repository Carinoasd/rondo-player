//! 要求送到一半視窗關了、手機斷線了：電腦還是把整件事做完，不能只做一半。
mod common;
#[path = "common/server.rs"]
#[allow(dead_code)]
mod server;
use common::wav;
use rondo_core::backup;
use serde_json::{json, Value};
use server::{until, Rig};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::sleep;

/// 只送出要求，不看回覆；丟掉回傳的連線就是斷線。
async fn send(port: u16, who: &str, path: &str, body: &Value) -> TcpStream {
    let body = body.to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{who}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    s
}

/// 送出要求，等 `us` 微秒就斷線。太快斷線時電腦可能根本沒收到，所以結果只能是全部做完或完全沒做。
async fn cut(port: u16, who: &str, path: &str, body: Value, us: u64) {
    let _s = send(port, who, path, &body).await;
    // 計時器只準到毫秒，太短的用等的
    let end = std::time::Instant::now() + Duration::from_micros(us);
    while std::time::Instant::now() < end {
        tokio::task::yield_now().await;
    }
}

async fn rig(tmp: &Path, songs: usize, secs: f64) -> Option<(Rig, Vec<i64>)> {
    let (data, music) = (tmp.join("資料"), tmp.join("音樂"));
    std::fs::create_dir_all(&data).unwrap();
    for i in 1..=songs {
        wav(&music.join(format!("{i:02}.wav")), secs, i as u8, &[("title", &format!("曲{i:02}")), ("artist", "人"), ("album", "專輯"), ("track", &i.to_string())]);
    }
    let r = Rig::new(&data, None).await?;
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    until("掃描完", async || r.app.scan_state()["result"].is_object() && r.app.scan_state()["running"] == false).await;
    let ids = serde_json::from_value(r.json("/api/ids?kind=all").await).unwrap();
    Some((r, ids))
}

/// mpv 真的在播第幾首（檔名），以及它手上有幾首。
async fn real(r: &Rig) -> (i64, i64) {
    let path = r.app.player.poke(json!(["get_property", "path"])).await.unwrap_or_default();
    let n = r.app.player.poke(json!(["get_property", "playlist-count"])).await.unwrap_or_default();
    (path.as_str().and_then(|p| Path::new(p).file_stem()?.to_str()?.parse().ok()).unwrap_or(-1), n.as_i64().unwrap_or(-1))
}

const WHEN: [u64; 6] = [0, 100, 200, 400, 700, 1200];

#[tokio::test]
async fn playing_and_the_queue_stay_in_step() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, ids)) = rig(tmp.path(), 12, 60.0).await else { return };
    let (mut bad, mut done) = (vec![], 0);
    for k in 0..36usize {
        assert_eq!(r.post("/api/do/play", &json!({"ids": ids[..6]}).to_string()).await.0, 200);
        until("開始播", async || real(&r).await == (1, 2)).await;
        let (what, body, song) = match k % 4 {
            0 => ("goto", json!({"index": 3, "id": ids[3]}), 4),
            1 => ("remove", json!({"index": 1, "id": ids[1]}), 1),
            2 => ("add", json!({"ids": [ids[8]], "next": true}), 1),
            _ => ("play", json!({"ids": ids[6..9]}), 7),
        };
        cut(r.port, "", &format!("/api/do/{what}"), body, WHEN[k % 6]).await;
        // 都有下一首；畫面說的就是真的在播的
        let ok = async || { let s = r.app.player.state(); real(&r).await == (song, 2) && s["track"] == ids[song as usize - 1] && s["playing"] == true };
        let same = async || r.app.player.queue().0 == ids[..6] && r.app.player.state()["track"] == ids[0] && real(&r).await == (1, 2);
        let end = std::time::Instant::now() + Duration::from_secs(3);
        while !ok().await && std::time::Instant::now() < end {
            sleep(Duration::from_millis(20)).await;
        }
        done += i32::from(ok().await);
        if !ok().await {
            if same().await { continue }
            bad.push(format!("{what} {} 微秒：畫面 {}，實際 {:?}", WHEN[k % 6], r.app.player.state()["track"], real(&r).await));
        } else if what == "play" {
            // 換掉的那份要能復原
            assert_eq!(r.post("/api/do/undo", "{}").await.0, 200);
            assert_eq!(r.app.player.queue().0, ids[..6], "{k}");
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert!(done > 24, "{done}");
    r.stop().await;
}

/// 讓播放核心停住（或接著跑）。電腦很忙時送出訊號不等於停住了，要等到真的停下來。
#[cfg(unix)]
async fn freeze(r: &Rig, on: bool, pid: Option<String>) -> String {
    let pid = match pid { Some(p) => p, None => r.app.player.poke(json!(["get_property", "pid"])).await.unwrap().to_string() };
    assert!(std::process::Command::new("kill").args([if on { "-STOP" } else { "-CONT" }, &pid]).status().unwrap().success());
    let stopped = || std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim_start().starts_with('T'));
    if on { until("停住", async || stopped()).await; }
    pid
}

/// 手機等不到回覆，已經改由手機自己播：電腦晚一點做完時，歌放好但不能出聲。
#[cfg(unix)]
#[tokio::test]
async fn a_late_answer_stays_quiet() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, ids)) = rig(tmp.path(), 4, 60.0).await else { return };
    let body = json!({"ids": ids[1..], "or_here": true});
    // 電腦開始處理了才斷線
    let leave = async || {
        let s = send(r.port, "", "/api/do/play", &body).await;
        until("收到", async || r.app.player.queue().0 == ids[1..]).await;
        drop(s);
        sleep(Duration::from_millis(100)).await;
    };
    for before in ["閒著", "播放中", "暫停"] {
        assert_eq!(r.post("/api/do/play", &json!({"ids": ids[..1]}).to_string()).await.0, 200);
        if before != "播放中" { r.post(if before == "閒著" { "/api/do/clear" } else { "/api/do/toggle" }, "{}").await; }
        // 播放核心停住一下，回覆一定比斷線晚
        let pid = freeze(&r, true, None).await;
        leave().await;
        freeze(&r, false, Some(pid)).await;
        until("放好", async || r.app.player.queue().0 == ids[1..] && r.app.player.poke(json!(["get_property", "pause"])).await == Ok(json!(true))).await;
        sleep(Duration::from_millis(300)).await;
        assert_eq!((&r.app.player.state()["playing"], real(&r).await), (&json!(false), (2, 2)), "{before}");
    }
    // 還停著的時候，有人在電腦按了別首：後按的要出聲
    let pid = freeze(&r, true, None).await;
    leave().await;
    let other = json!({"ids": ids[..1]}).to_string();
    let (x, _) = tokio::join!(r.post("/api/do/play", &other), async { sleep(Duration::from_millis(300)).await; freeze(&r, false, Some(pid)).await });
    assert_eq!(x.0, 200);
    until("播後按的", async || r.app.player.queue().0 == ids[..1] && r.app.player.poke(json!(["get_property", "pause"])).await == Ok(json!(false))).await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(r.app.player.state()["playing"], true);
    // 有人在等的照常播
    assert_eq!(r.post("/api/do/play", &body.to_string()).await.0, 200);
    until("開始播", async || r.app.player.state()["playing"] == true).await;
    r.stop().await;
}

/// 移到手機、移回電腦：一定只剩一邊有。
#[tokio::test]
async fn a_moved_queue_is_in_one_place() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, ids)) = rig(tmp.path(), 4, 60.0).await else { return };
    assert_eq!(r.post("/api/remote", r#"{"on": true}"#).await.0, 200);
    let port = r.json("/api/remote").await["port"].as_u64().unwrap() as u16;
    let code = r.post("/api/remote/invite", "{}").await.1["code"].clone();
    let ask = async |who: &str, method: &str, path: &str, body: &str| {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{who}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).await.unwrap();
        all
    };
    let all = ask("", "POST", "/pair", &json!({"code": code, "app": true}).to_string()).await;
    let token = serde_json::from_str::<Value>(all.split("\r\n\r\n").nth(1).unwrap()).unwrap()["token"].as_str().unwrap().to_string();
    let (who, me) = (format!("Authorization: Bearer {token}\r\n"), r.json("/api/remote").await["phones"][0]["id"].clone());
    assert_eq!(r.post("/api/remote/allow", &json!({"id": me, "play": true}).to_string()).await.0, 200);
    let zone = async || serde_json::from_str::<Value>(ask(&who, "GET", "/api/zone", "").await.split("\r\n\r\n").nth(1).unwrap()).unwrap()["ids"].as_array().unwrap().len();
    let mut bad = vec![];
    for k in 0..24usize {
        assert_eq!(r.post("/api/do/play", &json!({"ids": ids}).to_string()).await.0, 200);
        let (from, to) = if k % 2 == 0 { (json!("computer"), me.clone()) } else { (me.clone(), json!("computer")) };
        if k % 2 == 1 {
            assert!(ask(&who, "POST", "/api/zones/move", &json!({"from": "computer", "to": me}).to_string()).await.starts_with("HTTP/1.1 200"));
        }
        cut(port, &who, "/api/zones/move", json!({"from": from, "to": to}), WHEN[k / 2 % 6]).await;
        sleep(Duration::from_millis(300)).await;
        let now = (r.app.player.queue().0.len(), zone().await);
        if now != (0, 4) && now != (4, 0) {
            bad.push(format!("{} {} 微秒：電腦 {}，手機 {}", if k % 2 == 0 { "移到手機" } else { "移回電腦" }, WHEN[k / 2 % 6], now.0, now.1));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    r.stop().await;
}

/// 按了還原，檢查到一半關掉視窗：照樣重新啟動並還原，不會留到以後才突然換掉新的資料。
#[tokio::test]
async fn a_restore_is_not_left_for_later() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, ids)) = rig(tmp.path(), 30, 0.3).await else { return };
    let data = tmp.path().join("資料");
    r.post("/api/do/like", &json!({"id": ids[0], "on": true}).to_string()).await;
    let file = backup::make(&data, &data.join("backups"), backup::Kind::Manual).unwrap();
    r.post("/api/do/like", &json!({"id": ids[1], "on": true}).to_string()).await;
    cut(r.port, "", "/api/backup/restore", json!({"path": file}), 20_000).await;
    server::within(20, "重新啟動", async || r.app.restarting() && r.task.is_finished()).await;
    drop(r);
    let r = Rig::new(&data, None).await.unwrap();
    assert_eq!(r.json("/api/ids?kind=liked").await, json!([ids[0]]));
    // 說得出來發生了什麼：沒看到就關掉的，下次還會說；按過「知道了」就不再說
    assert_eq!(r.json("/api/notices").await["list"].as_array().unwrap().len(), 1);
    r.stop().await;
    let r = Rig::new(&data, None).await.unwrap();
    assert!(r.json("/api/notices").await["list"][0].as_str().unwrap().starts_with("已還原 20"));
    assert_eq!(r.post("/api/notices", "{}").await.0, 200);
    r.stop().await;
    let r = Rig::new(&data, None).await.unwrap();
    assert_eq!(r.json("/api/notices").await["list"], json!([]));
    r.stop().await;
}

/// 整批更正、換音樂資料夾的位置：後面的重新整理與掃描也要做。
#[tokio::test]
async fn edits_and_moved_folders_are_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, ids)) = rig(tmp.path(), 40, 0.3).await else { return };
    cut(r.port, "", "/api/edit", json!({"kind": "track", "ids": ids, "set": {"title": "改了"}}), 2000).await;
    until("畫面換成新的", async || r.json(&format!("/api/rows?ids={}", ids[0])).await[0]["title"] == "改了").await;
    let (from, to) = (tmp.path().join("音樂"), tmp.path().join("搬家"));
    common::mv(&from, &to);
    let before = r.app.scan_state();
    cut(r.port, "", "/api/folders/move", json!({"from": from, "to": to, "do": true}), 5000).await;
    until("接著掃描", async || r.app.scan_state() != before && r.app.scan_state()["running"] == false && r.app.scan_state()["result"].is_object()).await;
    assert_eq!(r.json("/api/settings").await["folders"], json!([to]));
    r.stop().await;
}
