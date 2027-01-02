//! 播放中資料夾斷線：停在原位、說原因、連回來接著播；只是一個檔案不見的照樣跳過。
mod common;
#[path = "common/server.rs"]
#[allow(dead_code)]
mod server;
use common::wav;
use serde_json::{json, Value};
use server::{until, within, Rig};
use std::path::{Path, PathBuf};
use std::time::Duration;

const AWAY: &str = "音樂資料夾連不上，連回來會接著播";

async fn rig(tmp: &Path, secs: f64, roots: &[&str]) -> Option<(Rig, Vec<PathBuf>)> {
    let data = tmp.join("資料");
    std::fs::create_dir_all(&data).unwrap();
    let roots: Vec<PathBuf> = roots.iter().map(|r| tmp.join(r)).collect();
    for (n, root) in roots.iter().enumerate() {
        back(root);
        for i in 1..=3 {
            wav(&root.join(format!("{i:02}.wav")), secs, (n * 10 + i) as u8, &[("title", &format!("{n}-{i}")), ("artist", "人"), ("album", &format!("專輯{n}")), ("track", &i.to_string())]);
        }
    }
    let r = Rig::new(&data, None).await?;
    assert_eq!(r.post("/api/folders", &json!({"folders": roots}).to_string()).await.0, 200);
    until("掃描完", async || r.app.scan_state()["result"].is_object() && r.app.scan_state()["running"] == false).await;
    Some((r, roots))
}

async fn id(r: &Rig, title: &str) -> i64 {
    r.json("/api/tracks?limit=100").await.as_array().unwrap().iter().find(|t| t["title"] == title).unwrap()["id"].as_i64().unwrap()
}

async fn plays(r: &Rig, title: &str) -> Value {
    r.json("/api/tracks?limit=100").await.as_array().unwrap().iter().find(|t| t["title"] == title).unwrap()["plays"].clone()
}

/// 音樂資料夾是一個連結，拿掉就像斷線。不用改名：Windows 上裡面有檔案正在播就改不了。
fn real(root: &Path) -> PathBuf {
    root.with_extension("本體")
}

fn gone(root: &Path) -> PathBuf {
    #[cfg(windows)]
    std::fs::remove_dir(root).unwrap();
    #[cfg(not(windows))]
    std::fs::remove_file(root).unwrap();
    real(root)
}

fn back(root: &Path) {
    let to = real(root);
    std::fs::create_dir_all(&to).unwrap();
    // 連接點不需要系統管理員，符號連結要
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).args([root, &to]).stdout(std::process::Stdio::null()).status().unwrap().success());
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(&to, root).unwrap();
}

/// 換歌時剛好斷線：不會一路跳完，停在該播的那一首，回來從那裡播。
#[tokio::test]
async fn songs_wait_for_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, roots)) = rig(tmp.path(), 30.0, &["音樂"]).await else { return };
    let ids = [id(&r, "0-1").await, id(&r, "0-2").await, id(&r, "0-3").await];
    gone(&roots[0]);
    assert_eq!(r.post("/api/do/play", &json!({"ids": ids, "start": ids[1]}).to_string()).await.0, 200);
    let s = || r.app.player.state();
    until("停住", async || s()["error"] == AWAY && s()["track"] == ids[1] && s()["playing"] == false).await;
    back(&roots[0]);
    within(20, "接著播", async || s()["playing"] == true && s()["track"] == ids[1] && s()["pos"].as_f64().unwrap() > 0.5).await;
    until("不再說連不上", async || s()["error"].is_null()).await;
    assert_eq!(r.app.player.queue().0, ids);

    // 等的時候按暫停、換別首都照使用者的：回來也不自己出聲
    gone(&roots[0]);
    assert_eq!(r.post("/api/do/goto", &json!({"index": 0, "id": ids[0]}).to_string()).await.0, 200);
    until("又停住", async || s()["error"] == AWAY && s()["track"] == ids[0]).await;
    assert_eq!(r.post("/api/do/clear", "{}").await.0, 200);
    back(&roots[0]);
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(s()["playing"], false);
    r.stop().await;
}

/// 播到一半讀不到：播放核心會說播完了。不算聽過，停在拉到的地方，回來接著播。
#[tokio::test]
async fn half_a_song_is_not_the_end() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, roots)) = rig(tmp.path(), 240.0, &["音樂"]).await else { return };
    let ids = [id(&r, "0-1").await, id(&r, "0-2").await];
    let song = roots[0].join("01.wav");
    let whole = std::fs::read(&song).unwrap();
    assert_eq!(r.post("/api/do/play", &json!({"ids": ids}).to_string()).await.0, 200);
    let s = || r.app.player.state();
    until("在播", async || s()["pos"].as_f64().unwrap() > 0.5).await;
    // 開著的檔案改短，後面就讀不到了
    std::fs::OpenOptions::new().write(true).open(&song).unwrap().set_len(whole.len() as u64 / 4).unwrap();
    let to = gone(&roots[0]);
    assert_eq!(r.post("/api/do/seek", r#"{"to":100}"#).await.0, 200);
    until("停住", async || s()["error"] == AWAY && s()["track"] == ids[0] && s()["playing"] == false).await;
    assert_eq!((s()["pos"].as_f64().unwrap().round(), s()["dur"].as_f64().unwrap().round()), (100.0, 240.0));
    std::fs::write(to.join("01.wav"), &whole).unwrap();
    back(&roots[0]);
    within(20, "從 100 秒接著播", async || s()["playing"] == true && s()["track"] == ids[0] && s()["pos"].as_f64().unwrap() > 100.3).await;
    assert_eq!(plays(&r, "0-1").await, 0);

    // 檔案真的比較短、資料夾好好的：照舊算播完，換下一首
    std::fs::OpenOptions::new().write(true).open(&song).unwrap().set_len(whole.len() as u64 / 2 + 4).unwrap();
    assert_eq!(r.post("/api/do/seek", r#"{"to":119}"#).await.0, 200);
    until("換下一首", async || s()["track"] == ids[1] && s()["playing"] == true).await;
    until("記一次", async || plays(&r, "0-1").await == 1).await;
    r.stop().await;
}

/// 別的資料夾還好好的：跳過連不上的，不等它。只少了一個檔案也一樣。
#[tokio::test]
async fn other_folders_keep_playing() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, roots)) = rig(tmp.path(), 30.0, &["網路", "電腦"]).await else { return };
    let (far, near) = (id(&r, "0-1").await, id(&r, "1-1").await);
    let s = || r.app.player.state();
    gone(&roots[0]);
    assert_eq!(r.post("/api/do/play", &json!({"ids": [far, near]}).to_string()).await.0, 200);
    until("播電腦上的", async || s()["track"] == near && s()["playing"] == true && s()["pos"].as_f64().unwrap() > 0.5).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!((s()["track"].clone(), s()["playing"].clone()), (json!(near), json!(true)));
    back(&roots[0]);
    std::fs::remove_file(roots[0].join("01.wav")).unwrap();
    let two = id(&r, "0-2").await;
    assert_eq!(r.post("/api/do/play", &json!({"ids": [far, two]}).to_string()).await.0, 200);
    until("跳過不見的", async || s()["track"] == two && s()["playing"] == true).await;
    r.stop().await;
}

/// 整軌加 CUE 的檔案打不開：同一個檔案的好幾首都跳過，後面別的歌照樣播。
#[tokio::test]
async fn a_whole_disc_that_cannot_be_read_is_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let Some((r, roots)) = rig(tmp.path(), 30.0, &["音樂"]).await else { return };
    let disc = roots[0].join("整張");
    wav(&disc.join("片.wav"), 60.0, 99, &[]);
    std::fs::write(disc.join("片.cue"), "PERFORMER \"人\"\nTITLE \"整張\"\nFILE \"片.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"段1\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"段2\"\n    INDEX 01 00:20:00\n  TRACK 03 AUDIO\n    TITLE \"段3\"\n    INDEX 01 00:40:00\n").unwrap();
    assert_eq!(r.post("/api/scan", "{}").await.0, 200);
    until("分成三段", async || r.json("/api/tracks?limit=100").await.as_array().unwrap().iter().filter(|t| t["title"].as_str().unwrap().starts_with('段')).count() == 3).await;
    let ids = [id(&r, "段1").await, id(&r, "段2").await, id(&r, "段3").await, id(&r, "0-1").await];
    std::fs::rename(disc.join("片.wav"), disc.join("片.搬走")).unwrap();
    let s = || r.app.player.state();
    for n in 0..8 {
        assert_eq!(r.post("/api/do/play", &json!({"ids": ids}).to_string()).await.0, 200);
        within(10, &format!("第 {n} 次接到後面"), async || s()["track"] == ids[3] && s()["playing"] == true).await;
    }
    r.stop().await;
}
