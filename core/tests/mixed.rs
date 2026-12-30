//! 好幾個功能碰在一起的時候。真的伺服器、真的 mpv。
mod common;
#[path = "common/server.rs"]
mod server;
use rondo_core::library as lib;
use serde_json::{json, Value};
use server::{until, within, Rig};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

struct Home {
    _tmp: tempfile::TempDir,
    data: PathBuf,
    root: PathBuf,
}

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (data, root) = (tmp.path().join("資料"), tmp.path().join("音樂"));
        fs::create_dir_all(data.join("covers")).unwrap();
        fs::create_dir(&root).unwrap();
        Self { _tmp: tmp, data, root }
    }
    fn song(&self, rel: &str, sec: f64, tags: &[(&str, &str)]) {
        common::wav(&common::at(&self.root, rel), sec, rel.len() as u8, tags);
    }
    fn one(&self, sql: &str, arg: &str) -> i64 {
        lib::connect(&self.data.join("library.db")).unwrap().query_row(sql, [arg], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}：{e}"))
    }
    fn id(&self, rel: &str) -> i64 {
        self.one("SELECT id FROM tracks WHERE path=?", common::at(&self.root, rel).to_str().unwrap())
    }
    fn plays(&self, rel: &str) -> i64 {
        self.one("SELECT COUNT(*) FROM plays WHERE path=?", common::at(&self.root, rel).to_str().unwrap())
    }
    async fn open(&self) -> Option<Rig> {
        let r = Rig::new(&self.data, None).await?;
        post(&r, "/api/folders", json!({"folders": [self.root]})).await;
        within(60, "掃描完成", async || !r.app.scanning() && r.json("/api/library").await["scanning"] == false).await;
        Some(r)
    }
}

async fn post(r: &Rig, path: &str, v: Value) -> Value {
    let (code, out) = r.post(path, &v.to_string()).await;
    assert_eq!(code, 200, "{path} {v} → {out}");
    out
}

fn set(v: &Value) -> BTreeSet<i64> {
    v.as_array().into_iter().flatten().filter_map(Value::as_i64).collect()
}

/// 聽不到一半就換了佇列，切回來聽完：算一次。已經算過的不再算。
#[tokio::test]
async fn a_song_finished_after_switching_back_counts_once() {
    let h = Home::new();
    for (n, sec) in [("長/01.wav", 6.0), ("長/02.wav", 6.2), ("短/01.wav", 2.0), ("短/02.wav", 2.2)] {
        h.song(n, sec, &[("title", n), ("artist", "甲"), ("album", &n[..3])]);
    }
    let Some(r) = h.open().await else { return };
    let (long, short) = ([h.id("長/01.wav"), h.id("長/02.wav")], [h.id("短/01.wav"), h.id("短/02.wav")]);
    for (from, before) in [(1.5, 0), (4.0, 1)] {
        let was = h.plays("長/01.wav");
        post(&r, "/api/do/play", json!({"ids": long})).await;
        until("播到那裡", async || r.app.player.queue().0 == long && r.app.player.position().0 > from).await;
        post(&r, "/api/do/play", json!({"ids": short})).await;
        until("記下換掉的佇列", async || r.json("/api/queues").await.as_array().is_some_and(|l| l.len() == 1)).await;
        assert_eq!(h.plays("長/01.wav") - was, before);
        let kept = r.json("/api/queues").await[0]["id"].clone();
        post(&r, "/api/do/switch", json!({"id": kept})).await;
        until("第一首播完", async || r.app.player.queue() == (long.to_vec(), 1)).await;
        post(&r, "/api/do/toggle", json!({})).await;
        until("算好了", async || h.plays("長/01.wav") - was == 1).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(h.plays("長/01.wav") - was, 1);
    }
    r.stop().await;
}

/// 模擬喇叭開著時，低取樣率的歌也有套上。
#[tokio::test]
async fn low_rate_songs_keep_the_filters() {
    let h = Home::new();
    for rate in [44100, 32000, 22050] {
        assert!(std::process::Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("sine=f=440:d=4:r={rate}"), "-ac", "2"]).arg(h.root.join(format!("{rate}.flac"))).status().unwrap().success());
    }
    let Some(r) = h.open().await else { return };
    post(&r, "/api/eq", json!({"cross": 2})).await;
    for (rate, whole) in [(44100, true), (32000, false), (22050, false)] {
        post(&r, "/api/do/play", json!({"ids": [h.id(&format!("{rate}.flac"))]})).await;
        until("開始播", async || r.app.player.state()["playing"] == true && r.app.player.position().0 > 0.5).await;
        let f = r.app.player.filter();
        assert_ne!(r.app.player.state()["broken"], true, "{rate}：{f}");
        assert_eq!((f.contains("crossfeed"), f.contains("48000|88200")), (true, whole), "本來就可以的照舊：{f}");
    }
    r.stop().await;
}

/// 智慧清單的「作品」和作品頁抓到同樣的歌；更正過的人名打現在的名字也找得到。
#[tokio::test]
async fn smart_lists_agree_with_the_pages() {
    let h = Home::new();
    for i in 1..=3 {
        h.song(&format!("原聲/0{i}.wav"), 1.0 + f64::from(i), &[("title", &format!("劇伴{i}")), ("artist", "百石元"), ("album", "TVアニメ「けいおん!」オリジナルサウンドトラック"), ("composer", "前澤寛之")]);
    }
    h.song("單曲/01.wav", 5.0, &[("title", "Cagayake!GIRLS (TVアニメ「けいおん!」オープニングテーマ)"), ("artist", "桜高軽音部"), ("album", "Cagayake!GIRLS")]);
    h.song("單曲/02.wav", 6.0, &[("title", "Happy!? Sorry!!"), ("artist", "桜高軽音部"), ("album", "Cagayake!GIRLS")]);
    h.song("單曲/03.wav", 7.0, &[("title", "星 (TVアニメ「星の庭」エンディングテーマ)"), ("artist", "甲"), ("album", "星")]);
    let Some(r) = h.open().await else { return };
    let rule = async |f: &str, op: &str, v: &str| set(&post(&r, "/api/pl/preview", json!({"all": true, "rules": [{"f": f, "op": op, "v": v}], "sort": "title"})).await["ids"]);
    let works = r.json("/api/browse/works").await;
    for w in works.as_array().unwrap() {
        let page = set(&r.json(&format!("/api/ids?work={}", rondo_core::ext::net::enc(w["key"].as_str().unwrap()))).await);
        let name = w["title"].as_str().unwrap();
        assert_eq!((rule("work", "is", name).await, w["n"].as_u64()), (page.clone(), Some(page.len() as u64)), "{name}");
        let not = rule("work", "not", name).await;
        assert!(not.len() == 6 - page.len() && not.is_disjoint(&page), "{name}");
        let options = r.json(&format!("/api/pl/options?f=work&q={}", rondo_core::ext::net::enc(name))).await;
        assert_eq!(options[0]["n"], w["n"], "{name}");
    }
    assert_eq!(works.as_array().unwrap().len(), 2);
    let who = h.one("SELECT id FROM people WHERE name=?", "前澤寛之");
    post(&r, "/api/edit", json!({"kind": "person", "ids": [who], "set": {"name": "前澤寬之"}})).await;
    until("換了名字", async || rule("person", "is", "前澤寬之").await.len() == 3).await;
    assert_eq!((rule("person", "is", "前澤寛之").await.len(), rule("person", "is", "前澤").await.len(), rule("person", "not", "前澤寬之").await.len()), (3, 0, 3));
    r.stop().await;
}

/// 調過的歌詞時間跟著歌走：更正歌名、演出者、人名，或在外面改標籤都一樣。同名的另一首自己調過的不會被蓋掉。
#[tokio::test]
async fn a_lyrics_shift_follows_a_correction() {
    let h = Home::new();
    let song = |i: u32, title: &str| h.song(&format!("專/0{i}.wav"), 3.0 + f64::from(i), &[("title", title), ("artist", "甲"), ("album", "專")]);
    for i in 1..=5 {
        song(i, &format!("歌{i}"));
        fs::write(h.root.join(format!("專/0{i}.lrc")), "[00:00.50]第一句\n[00:01.50]第二句\n").unwrap();
    }
    let Some(r) = h.open().await else { return };
    let ids: Vec<i64> = (1..=5).map(|i| h.id(&format!("專/0{i}.wav"))).collect();
    for (n, i) in ids.iter().enumerate() {
        post(&r, &format!("/api/lyrics/{i}/shift"), json!({"to": 1.0 + n as f64})).await;
    }
    let shift = async |n: usize| r.json(&format!("/api/ext/lyrics/{}", ids[n])).await["shift"].as_f64().unwrap();
    let b = post(&r, "/api/edit", json!({"kind": "track", "ids": [ids[0]], "set": {"title": "更正後"}})).await;
    until("更正歌名", async || shift(0).await == 1.0).await;
    post(&r, "/api/edit", json!({"kind": "track", "ids": [ids[1]], "set": {"artist": [{"name": "乙"}]}})).await;
    until("更正演出者", async || shift(1).await == 2.0).await;
    let who = h.one("SELECT id FROM people WHERE name=?", "甲");
    post(&r, "/api/edit", json!({"kind": "person", "ids": [who], "set": {"name": "甲甲"}})).await;
    until("更正人名", async || shift(2).await == 3.0).await;
    post(&r, "/api/edit/undo", json!({"batch": b["batch"]})).await;
    until("復原", async || shift(0).await == 1.0).await;
    song(4, "外面改的");
    post(&r, "/api/scan", json!({})).await;
    until("外面改標籤", async || h.one("SELECT COUNT(*) FROM tracks WHERE title=?", "外面改的") == 1 && shift(3).await == 4.0).await;
    // 換成長度與名稱都不同的：是別的歌
    h.song("專/05.wav", 9.6, &[("title", "別的"), ("artist", "甲"), ("album", "專")]);
    post(&r, "/api/scan", json!({})).await;
    until("換成別首", async || h.one("SELECT COUNT(*) FROM tracks WHERE title=?", "別的") == 1).await;
    assert_eq!(shift(4).await, 0.0);
    r.stop().await;
}
