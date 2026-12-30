//! 用真正的 mpv（無聲輸出）測播放佇列。對應 tests/test_playback.py 與 tests/test_hostile.py。
mod common;
use common::make;
use rondo_core::eq::{chain, cross, Set, CROSS};
use rondo_core::loudness::{Around, Level};
use rondo_core::player::{Host, Player, Sleep, RESAMPLE, SAFE_OPEN};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

/// mpv 0.41 在 Windows 上的競爭：結束得比 SMTC 的視窗建好還快時，兩邊互相等，永遠不會結束。
const QUIET: &[&str] = if cfg!(windows) { &["--media-controls=no"] } else { &[] };

struct Songs {
    list: HashMap<i64, (String, String)>,
    played: Mutex<Vec<i64>>,
}

impl Host for Songs {
    fn lookup(&self, id: i64) -> Result<(String, String), String> {
        self.list.get(&id).cloned().ok_or_else(|| "找不到這首歌".into())
    }
    fn changed(&self, _: bool) {}
    fn played(&self, id: i64) {
        self.played.lock().unwrap().push(id);
    }
}

struct Rig {
    p: Arc<Player>,
    songs: Arc<Songs>,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new() -> Option<Self> {
        let mpv = common::mpv()?;
        let dir = tempfile::Builder::new().prefix("音").tempdir().unwrap();
        let mut list = HashMap::from([(9, (if cfg!(windows) { r"C:\沒有這個檔案.flac" } else { "/沒有這個檔案.flac" }.to_string(), "flac".to_string()))]);
        for i in 1..=4 {
            let f = dir.path().join(format!("{i} 曲.flac"));
            make(&f, 1.2, i as u32 * 200, &[]);
            list.insert(i, (f.to_str().unwrap().to_string(), "flac".to_string()));
        }
        let f = dir.path().join("6 長曲.flac");
        make(&f, 8.0, 900, &[]);
        list.insert(6, (f.to_str().unwrap().to_string(), "flac".to_string()));
        let f = dir.path().join("5 DSD 曲.dsf");
        fs::write(&f, dsf()).unwrap();
        list.insert(5, (f.to_str().unwrap().to_string(), "dsf".to_string()));
        // 壞的：一半認不出格式，一半像 MP3 卻沒有聲音
        for i in (11..=16).chain(21..=26) {
            let f = dir.path().join(format!("{i} 壞.flac"));
            fs::write(&f, if i % 2 == 0 { "這不是音檔。".repeat(300).into_bytes() } else { [&b"ID3\x04\0\0\0\0\x0f\x50"[..], &[0; 2000], "沒有聲音".repeat(300).as_bytes()].concat() }).unwrap();
            list.insert(i, (f.to_str().unwrap().to_string(), "flac".to_string()));
        }
        let songs = Arc::new(Songs { list, played: Mutex::default() });
        let p = Player::new(mpv, songs.clone(), None, true);
        p.start().await.unwrap();
        Some(Self { p, songs, _dir: dir })
    }

    fn state(&self) -> Value {
        self.p.state()
    }

    fn played(&self) -> Vec<i64> {
        self.songs.played.lock().unwrap().clone()
    }

    async fn until(&self, what: &str, f: impl Fn(&Value) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while !f(&self.state()) {
            assert!(Instant::now() < end, "等不到「{what}」：{}，已播 {:?}", self.state(), self.played());
            sleep(Duration::from_millis(10)).await;
        }
    }
}

fn at(i: i64) -> impl Fn(&Value) -> bool {
    move |s| s["index"] == i && s["pos"].as_f64().unwrap() > 0.1
}

/// 一秒的 DSD64 靜音。
fn dsf() -> Vec<u8> {
    let (rate, blocks) = (2_822_400u32, 87usize);
    let data = vec![0x69u8; blocks * 4096 * 2];
    let mut b = Vec::new();
    b.extend_from_slice(b"DSD ");
    [28u64, 28 + 52 + 12 + data.len() as u64, 0].iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
    b.extend_from_slice(b"fmt ");
    b.extend_from_slice(&52u64.to_le_bytes());
    [1, 0, 2, 2, rate, 1].iter().for_each(|x: &u32| b.extend_from_slice(&x.to_le_bytes()));
    b.extend_from_slice(&u64::from(rate).to_le_bytes());
    [4096u32, 0].iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(12 + data.len() as u64).to_le_bytes());
    b.extend(data);
    b
}

macro_rules! rig {
    () => {
        match Rig::new().await { Some(r) => r, None => return }
    };
}

#[tokio::test]
async fn plays_through_in_order_and_counts() {
    let r = rig!();
    r.p.play(vec![3, 1, 2], 0, false).await.unwrap();
    r.until("第三首", |s| s["index"] == 2).await;
    r.until("播完", |s| s["idle"] == true && r.played().len() == 3).await;
    assert_eq!(r.played(), [3, 1, 2]);
    r.p.stop().await;
}

/// 超過 260 字的路徑掃描得到，也要播得出來、量得到響度。
#[tokio::test]
async fn long_paths_play() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    // Mac 的路徑最長 1024 個位元組
    let dir = (0..if cfg!(target_os = "macos") { 5 } else { 6 }).fold(tmp.path().to_path_buf(), |p, i| p.join(format!("{i}{}", "長".repeat(55))));
    assert!(dir.to_str().unwrap().encode_utf16().count() > 260);
    fs::create_dir_all(&dir).unwrap();
    make(&tmp.path().join("a.flac"), 2.0, 440, &[]);
    let file = dir.join("曲.flac");
    fs::rename(tmp.path().join("a.flac"), &file).unwrap();
    let list = HashMap::from([(1, (file.to_str().unwrap().to_string(), "flac".to_string()))]);
    let p = Player::new(mpv.clone(), Arc::new(Songs { list, played: Mutex::default() }), None, true);
    p.start().await.unwrap();
    p.play(vec![1], 0, false).await.unwrap();
    let end = Instant::now() + Duration::from_secs(15);
    while !at(0)(&p.state()) {
        assert!(Instant::now() < end && p.state()["error"].is_null(), "{}", p.state());
        sleep(Duration::from_millis(10)).await;
    }
    p.stop().await;
    let r = rondo_core::loudness::measure(&mpv, &file, 2.0, None, &|| rondo_core::loudness::Pace::Go(1e9)).await;
    assert!(r.is_ok_and(|m| m.lufs.is_some()));
}

/// 畫面還沒更新就連按：位置已經往前移，仍要動到按下的那一首。
#[tokio::test]
async fn quick_presses_reach_the_song_on_screen() {
    let r = rig!();
    r.p.play(vec![1, 2, 3, 4, 2], 0, false).await.unwrap();
    r.until("開始", at(0)).await;
    assert!(r.p.remove_song(1, 2).await.unwrap());
    assert!(r.p.remove_song(2, 3).await.unwrap());
    assert_eq!(r.p.queue().0, [1, 4, 2]);
    // 已經移除的再按一次，不會移到別首
    assert!(!r.p.remove_song(1, 3).await.unwrap());
    assert_eq!(r.p.queue().0, [1, 4, 2]);
    r.p.goto_song(3, 4).await.unwrap();
    r.until("跳到按下的那首", |s| s["track"] == 4 && s["index"] == 1).await;
    r.p.goto_song(0, 3).await.unwrap();
    assert_eq!(r.state()["track"], 4);
    r.p.stop().await;
}

#[tokio::test]
async fn queue_edits_change_what_plays_next() {
    let r = rig!();
    r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
    r.until("開始", at(0)).await;
    r.p.add(vec![4], true).await.unwrap();
    assert_eq!(r.p.queue(), (vec![1, 4, 2, 3], 0));
    r.until("插播的歌", |s| s["index"] == 1).await;
    assert_eq!(r.state()["track"], 4);
    r.p.remove(0).await.unwrap();
    assert_eq!((&r.state()["track"], &r.state()["index"]), (&json!(4), &json!(0)));
    r.until("下一首", |s| s["index"] == 1).await;
    assert_eq!(r.state()["track"], 2);
    // 移除正在播的歌，接著播下一首
    r.p.remove(1).await.unwrap();
    assert_eq!(r.p.queue(), (vec![4, 3], 1));
    r.until("移除後續播", |s| s["track"] == 3 && s["playing"] == true).await;
    r.p.stop().await;
}

#[tokio::test]
async fn next_prev_repeat() {
    let r = rig!();
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("第一首", at(0)).await;
    r.p.next().await.unwrap();
    r.until("第二首", at(1)).await;
    r.p.prev().await.unwrap();
    r.until("回到第一首", at(0)).await;
    r.p.set_repeat("one").await.unwrap();
    r.until("單曲循環", |_| r.played().iter().filter(|x| **x == 1).count() >= 2).await;
    assert_eq!(r.state()["index"], 0);
    r.p.set_repeat("all").await.unwrap();
    r.until("全部循環：第二首", |s| s["index"] == 1).await;
    r.until("全部循環：第一首", |s| s["index"] == 0).await;
    r.p.stop().await;
}

#[tokio::test]
async fn pause_seek_and_missing_file() {
    let r = rig!();
    r.p.play(vec![9, 1], 0, false).await.unwrap();
    r.until("跳過壞檔", at(1)).await;
    r.p.toggle().await.unwrap();
    r.until("暫停", |s| s["playing"] == false && s["idle"] == false).await;
    r.p.seek(0.5).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    let pos = r.state()["pos"].as_f64().unwrap();
    assert!((pos - 0.5).abs() < 0.3, "{pos}"); // 暫停時 mpv 回報的位置會扣掉輸出緩衝
    r.p.stop().await;
}

/// 獨占時暫停十秒就讓出裝置；再按播放先拿回來，從原處接著播。
#[tokio::test]
async fn a_long_pause_lets_go_of_the_device() {
    let r = rig!();
    let excl = async || r.p.poke(serde_json::json!(["get_property", "audio-exclusive"])).await.unwrap();
    r.p.set_output(None, Some(true), false).await.unwrap();
    // 整數輸出再小就完全沒聲音：停在聽得到的最小一格，0 還是靜音
    let vol = async || r.p.poke(serde_json::json!(["get_property", "volume"])).await.unwrap().as_f64().unwrap();
    for (set, real) in [(5.0, 13.0), (0.0, 0.0), (40.0, 40.0)] {
        r.p.set_volume(set).await.unwrap();
        assert_eq!((vol().await, r.p.volume()), (real, set));
    }
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("播放", |s| s["pos"].as_f64().unwrap() > 0.2).await;
    r.p.toggle().await.unwrap();
    sleep(Duration::from_millis(300)).await;
    let before = r.state()["pos"].as_f64().unwrap();
    for i in 0..12 {
        r.p.doze().await;
        assert_eq!(excl().await == true, i < 10, "第 {i} 秒");
        sleep(Duration::from_secs(1)).await;
    }
    assert!(r.p.exclusive(), "設定沒有變");
    assert!((r.state()["pos"].as_f64().unwrap() - before).abs() < 0.1);
    r.p.toggle().await.unwrap();
    assert_eq!(excl().await, true);
    r.until("接著播", |s| s["playing"] == true && s["pos"].as_f64().unwrap() > before).await;
    assert!(r.state()["pos"].as_f64().unwrap() < before + 0.5, "{before} {}", r.state());
    r.until("播完", |s| s["idle"] == true).await;
    assert_eq!(*r.songs.played.lock().unwrap(), [1, 2], "播放次數各算一次");
    r.p.stop().await;
}

/// 檔案一直讀不到：告訴使用者，不自己跳過。
#[cfg(unix)]
#[tokio::test]
async fn a_file_that_never_answers_is_reported() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("睡著的硬碟.flac");
    assert!(std::process::Command::new("mkfifo").arg(&f).status().unwrap().success());
    let list = HashMap::from([(1, (f.to_str().unwrap().into(), "flac".into())), (2, (f.to_str().unwrap().into(), "flac".into()))]);
    let p = Player::new(mpv, Arc::new(Songs { list, played: Mutex::default() }), None, true);
    let _ = p.play(vec![1, 2], 0, false).await;
    let end = Instant::now() + Duration::from_secs(20);
    while p.state()["slow"] != true {
        assert!(Instant::now() < end, "{}", p.state());
        sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(p.state()["index"], 0);
    p.stop().await;
}

#[tokio::test]
async fn finished_queue_stays_silent_until_asked() {
    let r = rig!();
    r.p.play(vec![1], 0, false).await.unwrap();
    r.until("播完", |s| s["idle"] == true && r.played() == [1]).await;
    r.p.add(vec![2], false).await.unwrap();
    r.p.set_repeat("all").await.unwrap();
    sleep(Duration::from_millis(500)).await;
    assert_eq!((&r.state()["idle"], r.p.queue().0), (&json!(true), vec![1, 2]));
    r.p.toggle().await.unwrap();
    r.until("播下一首", |s| s["track"] == 2 && s["pos"].as_f64() > Some(0.1)).await;
    r.p.stop().await;
}

/// 佇列播完之後，「上一首」重播最後那首；拉進度只換位置、不出聲，按播放才從那裡開始，不多算一次。
#[tokio::test]
async fn a_finished_queue_can_be_moved() {
    let r = rig!();
    r.p.play(vec![1, 6], 1, false).await.unwrap();
    r.until("播完", |s| s["idle"] == true && r.played() == [6]).await;
    r.p.seek(5.0).await.unwrap();
    assert_eq!((&r.state()["pos"], &r.state()["idle"]), (&json!(5.0), &json!(true)));
    sleep(Duration::from_millis(300)).await;
    assert_eq!(r.state()["pos"], 5.0);
    r.p.toggle().await.unwrap();
    r.until("從那裡播完", |s| s["pos"].as_f64() > Some(5.1)).await;
    r.until("播完", |s| s["idle"] == true && s["index"] == 1).await;
    assert_eq!(r.played(), [6]);
    // 播完的這首比四秒長：重播它，不是跳到前一首；聽完再算一次
    r.p.prev().await.unwrap();
    r.until("重播", |s| s["track"] == 6 && s["playing"] == true && s["pos"].as_f64().is_some_and(|x| x > 0.1 && x < 4.0)).await;
    r.until("播完", |s| s["idle"] == true && r.played() == [6, 6]).await;
    // 睡眠定時停在中間那首的也一樣；拉了進度再按播放是這一首，不是下一首
    r.p.set_sleep(Some(Sleep::Track)).await.unwrap();
    r.p.play(vec![6, 1], 0, false).await.unwrap();
    r.until("停在第一首", |s| s["idle"] == true && s["index"] == 0 && s["pos"].as_f64() > Some(7.0)).await;
    r.p.seek(6.0).await.unwrap();
    r.p.toggle().await.unwrap();
    r.until("還是這首", |s| s["index"] == 0 && s["pos"].as_f64() > Some(6.1)).await;
    // 播完之後換成別的再復原：還是播完的樣子，按播放從頭播，不是只剩結尾那一下
    r.p.play(vec![2], 0, false).await.unwrap();
    r.until("播完", |s| s["idle"] == true && s["track"] == 2 && r.played().last() == Some(&2)).await;
    let old = r.p.shot();
    r.p.play(vec![6], 0, false).await.unwrap();
    r.until("別的", at(0)).await;
    r.p.back(&old, false).await.unwrap();
    r.until("放回來", |s| s["idle"] == true && s["track"] == 2).await;
    r.p.toggle().await.unwrap();
    r.until("從頭播", |s| s["playing"] == true && s["pos"].as_f64().is_some_and(|x| x > 0.0 && x < 0.5)).await;
    r.p.stop().await;
}

/// 播完一陣子之後才拉進度也一樣：長度還在，從拉到的地方開始播。
#[tokio::test]
async fn a_finished_queue_keeps_its_length() {
    let r = rig!();
    for wait in [0, 2000] {
        r.p.play(vec![1, 6], 1, false).await.unwrap();
        r.until("播完", |s| s["idle"] == true && s["pos"].as_f64() > Some(7.0)).await;
        sleep(Duration::from_millis(wait)).await;
        assert!(r.state()["dur"].as_f64() > Some(7.5), "{}", r.state());
        r.p.seek(5.0).await.unwrap();
        sleep(Duration::from_millis(wait / 2)).await;
        assert_eq!((&r.state()["pos"], &r.state()["idle"]), (&json!(5.0), &json!(true)));
        r.p.toggle().await.unwrap();
        r.until("從那裡開始", |s| s["playing"] == true && s["pos"].as_f64() > Some(5.1)).await;
        r.until("播完", |s| s["idle"] == true).await;
    }
    r.p.stop().await;
}

#[tokio::test]
async fn all_bad_files_stop_instead_of_looping() {
    let r = rig!();
    r.p.set_repeat("all").await.unwrap();
    r.p.play(vec![9, 9, 9], 0, false).await.unwrap();
    r.until("停下來", |s| s["idle"] == true && !s["error"].is_null()).await;
    sleep(Duration::from_millis(800)).await;
    assert_eq!(r.state()["idle"], true);
    // 之後仍能正常播放
    r.p.play(vec![1], 0, false).await.unwrap();
    r.until("恢復播放", at(0)).await;
    assert!(r.state()["error"].is_null());
    r.p.stop().await;
}

/// 連續五首放不出來就停，但那時第六首早就載入好了：好的照樣接著播，也壞的才停在那裡。
#[tokio::test]
async fn the_sixth_song_still_gets_its_turn() {
    for all in [[11, 12, 13, 14, 15, 16], [12, 14, 16, 22, 24, 26], [11, 13, 15, 21, 23, 25]] {
        let r = rig!();
        // 第一次看到的要先看標籤，第二次不用：兩種都一樣
        for _ in 0..2 {
            r.p.play([&all[..5], &[1]].concat(), 0, false).await.unwrap();
            r.until("第六首是好的", at(5)).await;
        }
        r.p.play([&all[..], &[1]].concat(), 0, false).await.unwrap();
        r.until("停在第六首", |s| s["idle"] == true && s["index"] == 5).await;
        sleep(Duration::from_millis(400)).await;
        assert_eq!((&r.state()["idle"], &r.state()["index"]), (&json!(true), &json!(5)), "{all:?}");
        r.p.stop().await;
    }
}

#[tokio::test]
async fn dsd_becomes_pcm_and_prune_keeps_playing() {
    let r = rig!();
    r.p.play(vec![5, 1, 2, 3], 0, false).await.unwrap();
    r.until("DSD", |s| s["pos"].as_f64() > Some(0.05) && s["out"]["out"]["samplerate"] == 176_400).await;
    r.p.prune(|i| i != 1 && i != 3).await.unwrap();
    assert_eq!(r.p.queue(), (vec![5, 2], 0));
    r.until("接著播還在的歌", |s| s["track"] == 2 && s["pos"].as_f64() > Some(0.1)).await;
    // 正在播的檔案不見了也讓它播完，不切斷；停下來之後才拿掉
    r.p.prune(|_| false).await.unwrap();
    assert_eq!(r.p.queue(), (vec![2], 0));
    assert_eq!(r.state()["playing"], true);
    r.until("播完", |s| s["idle"] == true).await;
    r.p.prune(|_| false).await.unwrap();
    r.until("全部移除", |s| s["count"] == 0 && s["idle"] == true).await;
    r.p.stop().await;
}

#[tokio::test]
async fn mpv_restarts_after_it_dies() {
    let r = rig!();
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("播放", at(0)).await;
    r.p.stop().await;
    r.p.restore(vec![2, 1], 1);
    r.p.toggle().await.unwrap();
    r.until("重新啟動後播放", at(1)).await;
    assert_eq!(r.state()["track"], 1);
    r.p.stop().await;
}

// ---------- 偽裝成音檔的播放清單 ----------

fn spawn(mpv: &Path, extra: &[&str], file: &Path) -> Child {
    Command::new(mpv).args(QUIET).args(["--no-config", "--no-video", "--ao=null", "--no-terminal", "--ytdl=no", "--load-scripts=no"]).args(extra).arg(file)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
}

fn finish(mut c: Child) -> Option<bool> {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(s) = c.try_wait().unwrap() {
            return Some(s.success());
        }
        if Instant::now() > end {
            let _ = c.kill();
            let _ = c.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn uri(p: &Path) -> String {
    let s = p.to_str().unwrap().replace('\\', "/");
    let s: String = s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"/:._-~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    format!("file://{}{s}", if s.starts_with('/') { "" } else { "/" })
}

#[test]
fn disguised_playlist_cannot_open_other_files() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    for n in ["seg.ts", "seg.mp4", "ok.flac"] {
        make(&d.join(n), 0.2, 440, &[]);
    }
    let u = uri(d);
    fs::write(d.join("hls.flac"), format!("#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:0.2,\n{u}/seg.ts\n#EXT-X-ENDLIST\n")).unwrap();
    fs::write(d.join("concat.flac"), "ffconcat version 1.0\nfile seg.ts\n").unwrap();
    fs::write(d.join("dash.flac"), format!(r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT0.2S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011"><Period><AdaptationSet mimeType="audio/mp4"><Representation id="1" bandwidth="1000"><BaseURL>{u}/seg.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#)).unwrap();
    let opens = |name: &str, extra: &[&str]| finish(spawn(&mpv, extra, &d.join(name))) == Some(true);
    assert!(opens("concat.flac", &["--demuxer=lavf"])); // 沒有防護時確實會開到別的檔案
    assert!(opens("ok.flac", &SAFE_OPEN));
    for n in ["hls.flac", "concat.flac", "dash.flac"] {
        assert!(!opens(n, &SAFE_OPEN), "{n}");
    }
}

/// 音檔的容器裡可以放任何編碼：MACE6 是 1990 年代的格式，內附的 FFmpeg 解這種檔案時可能寫出界。只有音樂會用的解碼器才能打開。
#[test]
fn unusual_decoders_are_refused() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let chunk = |id: &[u8], x: &[u8]| [id, &(x.len() as u32).to_be_bytes(), x].concat();
    let comm = [&[0, 1][..], &2400u32.to_be_bytes(), &[0, 8], &[0x40, 0x0d, 0xac, 0x44, 0, 0, 0, 0, 0, 0], b"MAC6\0\0"].concat();
    let body = [b"AIFC".to_vec(), chunk(b"COMM", &comm), chunk(b"SSND", &[0; 10_248])].concat();
    fs::write(d.join("mace.aiff"), chunk(b"FORM", &body)).unwrap();
    let plays = |name: &str, extra: &[&str]| {
        let out = Command::new(&mpv).args(QUIET).args(["--no-config", "--no-video", "--ao=null", "--untimed", "--ytdl=no", "--load-scripts=no"]).args(extra).arg(d.join(name))
            .stdin(Stdio::null()).output().unwrap();
        String::from_utf8_lossy(&out.stdout).contains("AO: [null]")
    };
    assert!(plays("mace.aiff", &SAFE_OPEN[..2])); // 沒有防護時確實會解碼
    assert!(!plays("mace.aiff", &SAFE_OPEN));
    let codecs = [("flac", "flac"), ("alac.m4a", "alac"), ("aac.m4a", "aac"), ("ac3.m4a", "ac3"), ("mp3", "libmp3lame"), ("vorbis.ogg", "libvorbis"), ("opus", "libopus"), ("wv", "wavpack"),
        ("16.wav", "pcm_s16le"), ("24.wav", "pcm_s24le"), ("32.wav", "pcm_s32le"), ("f32.wav", "pcm_f32le"), ("f64.wav", "pcm_f64le"), ("8.wav", "pcm_u8"),
        ("16.aiff", "pcm_s16be"), ("24.aiff", "pcm_s24be"), ("32.aiff", "pcm_s32be"), ("f32.aiff", "pcm_f32be")];
    for (ext, codec) in codecs {
        let name = format!("a.{ext}");
        assert!(Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i", "sine=d=0.2:r=48000", "-c:a", codec]).arg(d.join(&name)).stdin(Stdio::null()).status().unwrap().success());
        assert!(plays(&name, &SAFE_OPEN), "{name}");
    }
    fs::write(d.join("a.dsf"), dsf()).unwrap();
    assert!(plays("a.dsf", &SAFE_OPEN));
}

#[test]
fn disguised_playlist_stays_offline() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let srv = TcpListener::bind("127.0.0.1:0").unwrap();
    let u = format!("http://{}", srv.local_addr().unwrap());
    let hits = Arc::new(Mutex::new(0));
    let count = hits.clone();
    std::thread::spawn(move || {
        for mut s in srv.incoming().flatten() {
            *count.lock().unwrap() += 1;
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = s.read(&mut [0; 2048]);
            let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let cases = [
        ("m3u", format!("#EXTM3U\n{u}/m3u\n")),
        ("pls", format!("[playlist]\nFile1={u}/pls\nNumberOfEntries=1\n")),
        ("hls", format!("#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5,\n{u}/hls.ts\n#EXT-X-ENDLIST\n")),
        ("edl", format!("# mpv EDL v0\n{u}/edl\n")),
        ("concat", format!("ffconcat version 1.0\nfile {u}/concat\n")),
    ];
    let files: Vec<PathBuf> = cases.iter().map(|(k, v)| {
        let p = tmp.path().join(format!("{k}.flac"));
        fs::write(&p, v).unwrap();
        p
    }).collect();
    let run = |extra: &[&str], files: &[PathBuf]| {
        *hits.lock().unwrap() = 0;
        let all: Vec<Child> = files.iter().map(|f| spawn(&mpv, extra, f)).collect();
        for c in all {
            finish(c);
        }
        *hits.lock().unwrap()
    };
    assert!(run(&[], &files[..1]) > 0); // 沒有防護時確實會連網，表示這個測試有效
    assert_eq!(run(&SAFE_OPEN, &files), 0);
}

// ---------- 等化器 ----------

/// 用 mpv 把檔案播成 WAV，回傳取樣率與左聲道。
fn render(mpv: &Path, out: &Path, extra: &[String], files: &[&Path]) -> (u32, Vec<f64>) {
    let ok = Command::new(mpv).args(QUIET).args(["--no-config", "--no-video", "--no-terminal", "--ytdl=no", "--load-scripts=no", "--gapless-audio=weak", "--ao=pcm"]).arg(format!("--ao-pcm-file={}", out.display()))
        .args(extra).args(files).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
    assert!(ok);
    let b = fs::read(out).unwrap();
    let n = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let (rate, channels, bits) = (n(24), usize::from(b[22]), usize::from(b[34]));
    let at = b.windows(4).position(|w| w == b"data").unwrap() + 8;
    let size = bits / 8;
    let left = b[at..].chunks_exact(size * channels).map(|f| if size == 4 { f64::from(f32::from_le_bytes(f[..4].try_into().unwrap())) } else { f64::from(i16::from_le_bytes([f[0], f[1]])) / 32768.0 }).collect();
    (rate, left)
}

fn level(x: &[f64]) -> f64 {
    let m = &x[x.len() / 4..x.len() * 3 / 4];
    10.0 * (m.iter().map(|v| v * v).sum::<f64>() / m.len() as f64).log10()
}

#[test]
fn equalizer_matches_the_curve_and_stays_gapless() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let set = Set::import("x", "Preamp: -7 dB\nFilter 1: ON LSC Fc 105 Hz Gain 5 dB Q 0.7\nFilter 2: ON PK Fc 1000 Hz Gain -4 dB Q 1.4\nFilter 3: ON HSC Fc 9000 Hz Gain 3 dB Q 0.7").unwrap();
    let eq = [format!("--af={}", chain(&[set.stage()]).unwrap())];
    let tone = |name: &str, freq: u32, rate: u32, seconds: &str| {
        let f = tmp.path().join(name);
        assert!(Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("sine=f={freq}:r={rate}:d={seconds}")]).arg(&f).status().unwrap().success());
        f
    };
    // 畫面上的曲線就是實際聽到的增益；取樣率不變
    for (freq, rate) in [(60, 44100), (1000, 48000), (1000, 96000), (12000, 192_000), (1000, 22050)] {
        let f = tone(&format!("{freq}-{rate}.flac"), freq, rate, "1");
        let (_, plain) = render(&mpv, &tmp.path().join("a.wav"), &[], &[&f]);
        let (got, shaped) = render(&mpv, &tmp.path().join("b.wav"), &eq, &[&f]);
        assert_eq!(got, rate.max(44100));
        let (d, want) = (level(&shaped) - level(&plain), set.gain(f64::from(freq), f64::from(got)) + set.preamp());
        assert!((d - want).abs() < 0.1, "{freq} Hz、{rate}：{d:.2} dB，應為 {want:.2} dB");
    }
    // 換曲時一個取樣都不多不少
    let parts = [tone("1.wav", 441, 44100, "1"), tone("2.wav", 441, 44100, "1")];
    let files: Vec<&Path> = parts.iter().map(PathBuf::as_path).collect();
    assert_eq!(render(&mpv, &tmp.path().join("c.wav"), &eq, &files).1.len(), 88200);
    // DSD 轉成 PCM 後才套用
    let d = tmp.path().join("d.dsf");
    fs::write(&d, dsf()).unwrap();
    let rate = "--audio-samplerate=176400".to_string();
    assert_eq!(render(&mpv, &tmp.path().join("d.wav"), &[rate, eq[0].clone()], &[&d]).0, 176_400);
}

/// 用 SOFA 檔的響應播：和自己算的卷積一樣，長度不變，照歌曲的取樣率。
#[test]
fn sofa_matches_a_plain_convolution() {
    use base64::Engine;
    use rondo_core::{eq::link, sofa};
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let one = |at: usize, g: f32| (0..64).map(move |i| if i == at { g } else { 0.0 });
    let b: Vec<u8> = one(0, 1.0).chain(one(11, 0.5)).chain(one(12, 0.4)).chain(one(0, 0.9)).flat_map(f32::to_le_bytes).collect();
    let s = sofa::load(&json!([{"id": 1, "name": "x", "rate": 44100, "db": 0, "ir": base64::engine::general_purpose::STANDARD.encode(b)}])).remove(0);
    let dir = tmp.path().join("資料's [1], x;y=%3%");
    for song in [22050, 44100, 48000, 96000, 192_000] {
        let rate = sofa::rate(song);
        let ir = sofa::file(&s, &dir, rate).unwrap();
        let raw = fs::read(&ir).unwrap();
        let ir4: Vec<f64> = raw[44..].as_chunks::<4>().0.iter().map(|c| f64::from(f32::from_le_bytes(*c))).collect();
        // 左右不同的聲音，小聲到不會碰到上限
        let f = tmp.path().join("t.wav");
        assert!(Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("aevalsrc=0.3*sin(2*PI*441*t)|0.2*sin(2*PI*1713*t+1):s={song}:d=0.6"), "-c:a", "pcm_f32le"]).arg(&f).status().unwrap().success());
        let (out, dry) = (tmp.path().join("o.wav"), tmp.path().join("p.wav"));
        let plain = format!("--af={}", link(&["anull".into()], Some(rate)).unwrap());
        assert_eq!(render(&mpv, &dry, &[plain], &[&f]).0, rate);
        assert_eq!(render(&mpv, &out, &[format!("--af={}", link(&[sofa::stage(&ir)], Some(rate)).unwrap())], &[&f]).0, rate);
        let body = |p: &Path| { let b = fs::read(p).unwrap(); let at = b.windows(4).position(|w| w == b"data").unwrap() + 8; b[at..].as_chunks::<4>().0.iter().map(|c| f64::from(f32::from_le_bytes(*c))).collect::<Vec<_>>() };
        let (x, y) = (body(&dry), body(&out));
        assert_eq!(x.len(), y.len(), "{song}");
        let n = ir4.len() / 4;
        for i in (0..x.len() / 2).step_by(997) {
            for e in 0..2 {
                let want: f64 = (0..n.min(i + 1)).map(|k| x[(i - k) * 2] * ir4[k * 4 + e] + x[(i - k) * 2 + 1] * ir4[k * 4 + 2 + e]).sum();
                assert!((y[i * 2 + e] - want).abs() < 2e-5, "{song} {i} {e}: {} {want}", y[i * 2 + e]);
            }
        }
        // 滿格也不會破音
        assert!(Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("aevalsrc=2*random(0)-1|2*random(1)-1:s={song}:d=0.6"), "-c:a", "pcm_f32le"]).arg(&f).status().unwrap().success());
        render(&mpv, &out, &[format!("--af={}", link(&[sofa::stage(&ir)], Some(rate)).unwrap())], &[&f]);
        assert!(body(&out).iter().all(|v| v.abs() <= 1.0), "{song}");
    }
}

struct Shaped(Songs, Mutex<Option<String>>);

impl Host for Shaped {
    fn lookup(&self, id: i64) -> Result<(String, String), String> { self.0.lookup(id) }
    fn changed(&self, _: bool) {}
    fn played(&self, id: i64) { self.0.played(id) }
    fn filter(&self, _: &str, _: Option<i64>, _: Option<&mut Level>) -> Option<String> { self.1.lock().unwrap().clone() }
}

#[tokio::test]
async fn switching_the_equalizer_off_restores_the_path() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("a.flac");
    make(&f, 20.0, 440, &[]);
    let songs = Songs { list: HashMap::from([(1, (f.to_str().unwrap().into(), "flac".into())), (2, (f.to_str().unwrap().into(), "flac".into()))]), played: Mutex::default() };
    let host = Arc::new(Shaped(songs, Mutex::default()));
    let p = Player::new(mpv, host.clone(), None, true);
    p.start().await.unwrap();
    p.play(vec![1], 0, false).await.unwrap();
    let wait = async |f: &dyn Fn(&Value) -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !f(&p.state()) {
            assert!(Instant::now() < end, "{}", p.state());
            sleep(Duration::from_millis(10)).await;
        }
    };
    wait(&|s| s["pos"].as_f64() > Some(0.2)).await;
    let before = p.state()["out"].clone();
    *host.1.lock().unwrap() = chain(&[Set::import("x", "Filter 1: ON PK Fc 1000 Hz Gain 4 dB Q 1").unwrap().stage()]);
    p.refilter().await.unwrap();
    wait(&|s| s["out"]["out"]["format"] == "float" && s["playing"] == true).await;
    // 播放中的位置不會跳走，佇列也照常
    assert_eq!(p.state()["index"], 0);
    assert!(p.extend(vec![2], || true).await.unwrap() && !p.extend(vec![2], || false).await.unwrap());
    *host.1.lock().unwrap() = None;
    p.refilter().await.unwrap();
    wait(&|s| s["out"] == before && s["playing"] == true).await;
    assert_eq!((p.filter().as_str(), p.queue().0), ("", vec![1, 2]));
    // 從正在播的歌開始電台：不中斷，只留這一首
    let at = p.position().0;
    p.keep_or_play(1).await.unwrap();
    assert!(p.queue() == (vec![1], 0) && p.position().0 >= at);
    p.keep_or_play(2).await.unwrap();
    assert_eq!(p.queue(), (vec![2], 0));
    p.stop().await;
}

// ---------- 音量平衡 ----------

fn wav(f: &Path) -> Vec<u8> {
    let b = fs::read(f).unwrap();
    b[b.windows(4).position(|w| w == b"data").unwrap() + 8..].to_vec()
}

/// 照 Rondo 的載入方式播到檔案：每一首各自帶著濾鏡參數。
fn dump(mpv: &Path, out: &Path, songs: &[(&Path, &str)]) -> Vec<u8> {
    let mut c = Command::new(mpv);
    c.args(QUIET).args(["--no-config", "--no-video", "--no-terminal", "--ytdl=no", "--load-scripts=no", "--gapless-audio=weak", "--ao=pcm"]).arg(format!("--ao-pcm-file={}", out.display())).args(SAFE_OPEN);
    for (f, af) in songs {
        c.args(["--{", &format!("--af={af}")]).arg(f).arg("--}");
    }
    assert!(c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success());
    wav(out)
}

/// 關閉時逐位元相同；打開時每首歌剛好從第一個取樣開始換增益，一個取樣都不多不少。
#[test]
fn leveling_off_is_bit_exact_and_on_is_gapless() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let f = |n: &str| tmp.path().join(n);
    let run = |a: &[&str], to: &Path| assert!(Command::new("ffmpeg").args(["-v", "error", "-y"]).args(a).arg(to).stdin(Stdio::null()).status().unwrap().success());
    for (rate, fmt, raw) in [("44100", "s16", "s16le"), ("96000", "s32", "s32le")] {
        // 一段連續的雜訊從中間切開，切點不在任何整數位置
        run(&["-f", "lavfi", "-i", &format!("anoisesrc=r={rate}:d=2:a=0.4:s=7"), "-ac", "2", "-sample_fmt", fmt, "-bits_per_raw_sample", "24"], &f("all.flac"));
        run(&["-i", f("all.flac").to_str().unwrap(), "-af", "atrim=end_sample=40001"], &f("1.flac"));
        run(&["-i", f("all.flac").to_str().unwrap(), "-af", "atrim=start_sample=40001,asetpts=N/SR/TB"], &f("2.flac"));
        run(&["-i", f("all.flac").to_str().unwrap(), "-f", raw], &f("raw"));
        let want = fs::read(f("raw")).unwrap();
        let (one, two) = (f("1.flac"), f("2.flac"));
        assert!(dump(&mpv, &f("off.wav"), &[(&one, ""), (&two, "")]) == want, "{fmt}：關閉時要和檔案內容逐位元相同");
        let old = Command::new(&mpv).args(QUIET).args(["--no-config", "--no-video", "--no-terminal", "--ytdl=no", "--load-scripts=no", "--gapless-audio=weak", "--ao=pcm"]).arg(format!("--ao-pcm-file={}", f("old.wav").display()))
            .args([&one, &two]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
        assert!(old && fs::read(f("old.wav")).unwrap() == fs::read(f("off.wav")).unwrap(), "{fmt}：要和 0.4.0 的載入方式相同");
        let stage = |db| chain(&[Level { db: Some(db), ..Level::default() }.stage()]).unwrap();
        let got = dump(&mpv, &f("on.wav"), &[(&one, &stage(-6.0)), (&two, &stage(-12.0))]);
        assert_eq!(got.len() / 8, want.len() / if fmt == "s16" { 4 } else { 8 }, "取樣數不變");
        let got: Vec<f64> = got.as_chunks().0.iter().map(|b| f64::from(f32::from_le_bytes(*b))).collect();
        let want: Vec<f64> = if fmt == "s16" { want.as_chunks().0.iter().map(|b| f64::from(i16::from_le_bytes(*b)) / 32768.0).collect() }
            else { want.as_chunks().0.iter().map(|b| f64::from(i32::from_le_bytes(*b)) / 2_147_483_648.0).collect() };
        let worst = got.iter().zip(&want).enumerate().map(|(i, (g, w))| (g - w * 10f64.powf(if i < 80002 { -0.3 } else { -0.6 })).abs()).fold(0.0, f64::max);
        assert!(worst < 1e-7, "{fmt}：接點沒有對準，差了 {worst}");
    }
}

struct Leveled {
    songs: Songs,
    on: Mutex<bool>,
    gain: Mutex<HashMap<i64, f64>>,
}

impl Host for Leveled {
    fn lookup(&self, id: i64) -> Result<(String, String), String> { self.songs.lookup(id) }
    fn changed(&self, _: bool) {}
    fn played(&self, id: i64) { self.songs.played(id) }
    fn level(&self, at: Around, _: Option<&Level>) -> Option<Level> {
        self.on.lock().unwrap().then(|| Level { db: self.gain.lock().unwrap().get(&at.id).copied(), ..Level::default() })
    }
    fn filter(&self, _: &str, _: Option<i64>, level: Option<&mut Level>) -> Option<String> { chain(&level.map(|l| l.stage()).into_iter().collect::<Vec<_>>()) }
}

#[tokio::test]
async fn each_song_carries_its_own_gain() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let mut list = HashMap::new();
    for i in 1..=3 {
        let f = tmp.path().join(format!("{i}.flac"));
        make(&f, if i == 2 { 1.0 } else { 9.0 }, 440, &[]);
        list.insert(i, (f.to_str().unwrap().to_string(), "flac".to_string()));
    }
    let host = Arc::new(Leveled { songs: Songs { list, played: Mutex::default() }, on: Mutex::new(false), gain: Mutex::new(HashMap::from([(1, -3.0), (2, -5.0)])) });
    let p = Player::new(mpv, host.clone(), None, true);
    p.start().await.unwrap();
    p.play(vec![2, 1, 3], 0, false).await.unwrap();
    let wait = async |what: &str, f: &dyn Fn(&Value) -> bool| {
        let end = Instant::now() + Duration::from_secs(15);
        while !f(&p.state()) {
            assert!(Instant::now() < end, "等不到「{what}」：{}", p.state());
            sleep(Duration::from_millis(10)).await;
        }
    };
    wait("第一首", &|s| s["out"]["out"]["format"] == "s16").await;
    assert!(p.filter().is_empty() && p.state()["level"].is_null());
    // 播放中打開：這首立刻換，已經預載的下一首也跟著
    *host.on.lock().unwrap() = true;
    p.refilter().await.unwrap();
    assert!(p.state()["level"]["db"] == -5.0 && p.filter().contains("volume=-5.00dB"), "{}", p.filter());
    wait("輸出改成浮點", &|s| s["out"]["out"]["format"] == "float").await;
    wait("第二首", &|s| s["index"] == 1 && s["pos"].as_f64() > Some(0.1)).await;
    assert!(p.state()["level"]["db"] == -3.0 && p.filter().contains("volume=-3.00dB"));
    // 下一首剛剛才分析好
    host.gain.lock().unwrap().insert(3, -9.0);
    p.relevel().await.unwrap();
    assert_eq!(p.state()["level"]["db"], -3.0, "正在播的不動");
    p.seek(8.5).await.unwrap();
    wait("第三首", &|s| s["index"] == 2 && s["pos"].as_f64() > Some(0.1)).await;
    assert_eq!(p.state()["level"]["db"], -9.0);
    // 關掉：回到原樣
    *host.on.lock().unwrap() = false;
    p.refilter().await.unwrap();
    wait("回到原樣", &|s| s["out"]["out"]["format"] == "s16" && s["playing"] == true).await;
    assert!(p.filter().is_empty() && p.state()["level"].is_null() && p.state()["broken"] == false);
    // 媒體鍵的播放與暫停重複按也不會反過來
    for on in [false, false, true, true] {
        p.set_playing(on).await.unwrap();
        wait("暫停或播放", &|s| s["playing"] == on).await;
    }
    p.stop().await;
}

/// 沒有能用的輸出裝置：停在這一首並說明原因，不會把整個佇列跳完。
#[tokio::test]
async fn without_an_output_device_it_stops_at_once() {
    let r = rig!();
    let gone = if cfg!(target_os = "macos") { "coreaudio/{1}" } else { "wasapi/{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}" };
    let p = Player::new(common::mpv().unwrap(), r.songs.clone(), Some(&json!({"device": gone})), false);
    p.start().await.unwrap();
    for _ in 0..2 {
        p.play(vec![1, 2, 3, 4], 1, false).await.unwrap();
        let end = Instant::now() + Duration::from_secs(15);
        while p.state()["error"].is_null() || p.state()["idle"] != true {
            assert!(Instant::now() < end, "{}", p.state());
            sleep(Duration::from_millis(20)).await;
        }
        sleep(Duration::from_millis(500)).await;
        let s = p.state();
        assert_eq!((&s["index"], &s["playing"], &s["error"]), (&json!(1), &json!(false), &json!("輸出裝置無法使用")));
    }
    assert!(r.played().is_empty());
    // 換成能用的裝置就能從同一首開始；這裡用不出聲的代替
    r.p.play(vec![1], 0, false).await.unwrap();
    r.until("恢復播放", at(0)).await;
    p.stop().await;
}

/// 移動與插入時，正在播的歌不中斷，下一首照新的順序。
#[tokio::test]
async fn moving_songs_keeps_the_music_going() {
    let r = rig!();
    r.p.play(vec![1, 2, 3, 4], 1, false).await.unwrap();
    r.until("開始", at(1)).await;
    r.p.shift_to(1, 2, 4).await.unwrap(); // 正在播的移到最後
    assert_eq!(r.p.queue(), (vec![1, 3, 4, 2], 3));
    r.p.shift_to(3, 2, 0).await.unwrap();
    assert_eq!(r.p.queue(), (vec![2, 1, 3, 4], 0));
    r.p.shift_to(3, 4, 1).await.unwrap();
    assert_eq!(r.p.queue(), (vec![2, 4, 1, 3], 0));
    r.p.shift_to(1, 4, 2).await.unwrap(); // 原地
    assert!(r.p.shift_to(1, 9, 0).await.is_err() && r.p.shift_to(99, 1, 0).await.is_err() && r.p.shift_to(-1, 1, 0).await.is_err());
    r.p.add_at(vec![3], 0).await.unwrap();
    assert_eq!(r.p.queue(), (vec![3, 2, 4, 1, 3], 1));
    assert_eq!(r.played(), [0i64; 0], "沒有重新開始");
    r.until("下一首", at(2)).await;
    assert_eq!((r.state()["track"].clone(), r.played()), (json!(4), vec![2]));
    r.p.stop().await;
}

#[tokio::test]
async fn going_back_to_an_earlier_queue() {
    let r = rig!();
    r.p.play(vec![1, 6, 3], 1, false).await.unwrap();
    r.until("開始", at(1)).await;
    r.p.seek(6.0).await.unwrap();
    r.until("算過一次", |s| r.played() == [6] && s["pos"].as_f64().unwrap() > 5.9).await;
    let old = r.p.shot();
    // 改播別的再回來：從停下來的地方接著，不重複計數
    r.p.play(vec![4, 2], 1, false).await.unwrap();
    r.until("別的", at(1)).await;
    r.p.back(&old, false).await.unwrap();
    assert_eq!(r.p.queue(), (vec![1, 6, 3], 1));
    r.until("接著播", |s| s["index"] == 1 && s["pos"].as_f64().unwrap() >= old.pos).await;
    r.until("下一首", |s| s["index"] == 2).await;
    assert_eq!(r.played(), [6]);
    r.until("播完", |s| s["idle"] == true && r.played() == [6, 3]).await;
    // 只改了幾首：不打斷正在播的
    r.p.play(vec![1, 2, 3], 1, false).await.unwrap();
    r.until("開始", at(1)).await;
    let old = r.p.shot();
    r.p.remove(0).await.unwrap();
    let pos = r.state()["pos"].as_f64().unwrap();
    r.p.back(&old, true).await.unwrap();
    assert!(r.p.queue() == (vec![1, 2, 3], 1) && r.state()["pos"].as_f64().unwrap() >= pos);
    r.until("順序對", at(2)).await;
    // 暫停中被換掉，回來仍然是暫停
    r.p.toggle().await.unwrap();
    r.until("暫停", |s| s["playing"] == false).await;
    let old = r.p.shot();
    r.p.play(vec![4], 0, false).await.unwrap();
    r.until("別的", at(0)).await;
    r.p.back(&old, false).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    assert!(r.state()["index"] == 2 && r.state()["playing"] == false);
    // 清空前沒有在播：放回來也不出聲
    r.p.clear().await.unwrap();
    r.p.restore(vec![1, 2], 1);
    let old = r.p.shot();
    r.p.clear().await.unwrap();
    r.p.back(&old, false).await.unwrap();
    assert!(r.p.queue() == (vec![1, 2], 1) && r.state()["playing"] == false);
    r.p.stop().await;
}

/// 模擬喇叭開著時，不管什麼取樣率都有套上，前後的歌才不會一首特別大聲。
#[test]
fn crossfeed_works_at_every_rate() {
    use rondo_core::eq::{lift, link};
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let stages = ["volume=volume=-9dB:precision=double".to_string(), cross(2).unwrap()];
    let mut all = Vec::new();
    for rate in [8000, 11025, 16000, 22050, 24000, 32000, 37800, 44100, 48000, 50000, 64000, 88200, 96000, 192_000] {
        let f = tmp.path().join("a.wav");
        assert!(Command::new("ffmpeg").args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("sine=f=440:r={rate}:d=1"), "-ac", "2"]).arg(&f).status().unwrap().success());
        let (_, plain) = render(&mpv, &tmp.path().join("p.wav"), &[], &[&f]);
        let (got, shaped) = render(&mpv, &tmp.path().join("q.wav"), &[format!("--af={}", link(&stages, lift(rate)).unwrap())], &[&f]);
        let d = level(&shaped) - level(&plain);
        eprintln!("{rate} Hz → {got} Hz：{d:.2} dB");
        assert!(got >= 44100 && (d + 13.28).abs() < 0.1, "{rate}：{d:.2} dB");
        all.push(got);
    }
    assert_eq!(all, [48000, 44100, 48000, 44100, 48000, 48000, 44100, 44100, 48000, 44100, 48000, 88200, 96000, 192_000]);
}

/// 交叉饋送：最不利的方波也不能超過原本的最大值，兩邊相同的聲音只變小、不變形。
#[test]
fn crossfeed_never_clips() {
    if !common::has_ffmpeg() { return }
    let run = |source: &str, n: usize| {
        let o = Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i", source, "-af", &format!("aformat=dblp,{}", cross(n).unwrap()), "-f", "f64le", "-"]).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        o.stdout.as_chunks::<8>().0.iter().map(|b| f64::from_le_bytes(*b)).collect::<Vec<_>>()
    };
    for n in 1..=CROSS.len() {
        for rate in [44100, 192_000] {
            let x = run(&format!("aevalsrc=sgn(sin(2*PI*90*t))|sgn(sin(2*PI*131*t+1)):s={rate}:d=2"), n);
            assert!(x.len() > 100_000 && x.iter().all(|v| v.abs() <= 1.0), "{n} {rate}");
        }
        let x = run("aevalsrc=sin(2*PI*200*t)|sin(2*PI*200*t):s=44100:d=1", n);
        assert!(x.chunks(2).all(|v| (v[0] - v[1]).abs() < 1e-9), "{n}");
        assert!((x.iter().fold(0.0, |a: f64, b| a.max(b.abs())) - CROSS[n - 1].2).abs() < 1e-3);
    }
    assert!(cross(0).is_none() && cross(CROSS.len() + 1).is_none());
}

/// 44.1 換 48 kHz 時，聽得到的高頻不能少。
#[test]
fn resampling_keeps_the_treble() {
    let Some(mpv) = common::mpv() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (src, out) = (dir.path().join("20k.wav"), dir.path().join("o.raw"));
    let ok = Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i", "aevalsrc=0.5*sin(2*PI*20000*t):s=44100:d=1", "-c:a", "pcm_f32le"]).arg(&src).status().unwrap();
    assert!(ok.success());
    let level = |extra: &[&str]| {
        let ok = Command::new(&mpv).args(QUIET).args(["--no-config", "--no-video", "--no-terminal", "--ao=pcm", "--ao-pcm-waveheader=no", "--audio-format=float", "--audio-samplerate=48000"])
            .arg(format!("--ao-pcm-file={}", out.display())).args(extra).arg(&src).status().unwrap();
        assert!(ok.success());
        let x: Vec<f64> = fs::read(&out).unwrap().as_chunks::<4>().0.iter().map(|b| f64::from(f32::from_le_bytes(*b))).collect();
        let mid = &x[x.len() / 4..x.len() * 3 / 4];
        20.0 * ((2.0 * mid.iter().map(|v| v * v).sum::<f64>() / mid.len() as f64).sqrt() / 0.5).log10()
    };
    let (old, new) = (level(&[]), level(&RESAMPLE.map(|(k, v, _)| format!("--{k}={v}")).each_ref().map(String::as_str)));
    assert!(new.abs() < 0.1 && old < -3.0, "原本 {old:.2} dB，現在 {new:.2} dB");
}

/// 整軌：歌曲編號 -> 檔案的哪一段。
struct Cuts(Songs, HashMap<i64, (f64, Option<f64>)>);

impl Host for Cuts {
    fn lookup(&self, id: i64) -> Result<(String, String), String> { self.0.lookup(id) }
    fn cut(&self, id: i64) -> Result<Option<(f64, Option<f64>)>, String> { Ok(self.1.get(&id).copied()) }
    fn changed(&self, _: bool) {}
    fn played(&self, id: i64) { self.0.played(id) }
}

#[tokio::test]
async fn songs_inside_one_file() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let (f, g) = (tmp.path().join("全.flac"), tmp.path().join("單.flac"));
    make(&f, 24.0, 440, &[]);
    make(&g, 9.0, 440, &[]);
    let list = [(1, &f), (2, &f), (3, &f), (4, &g)].map(|(i, p)| (i, (p.to_str().unwrap().to_string(), "flac".to_string())));
    let cuts = HashMap::from([(1, (0.0, Some(1.0))), (2, (1.0, Some(12.0))), (3, (12.0, None))]);
    let host = Arc::new(Cuts(Songs { list: HashMap::from(list), played: Mutex::default() }, cuts));
    let p = Player::new(mpv, host.clone(), None, true);
    p.start().await.unwrap();
    let wait = async |what: &str, f: &dyn Fn(&Value) -> bool| {
        let end = Instant::now() + Duration::from_secs(10);
        while !f(&p.state()) {
            assert!(Instant::now() < end, "{what}：{}", p.state());
            sleep(Duration::from_millis(10)).await;
        }
    };
    let near = |v: &Value, x: f64| v.as_f64().is_some_and(|v| (v - x).abs() < 0.3);
    p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
    wait("第一首", &|s| s["track"] == 1 && near(&s["dur"], 1.0)).await;
    // 接到同一個檔案的下一段：位置從頭算，長度是這一段的
    wait("第二首", &|s| s["track"] == 2 && s["pos"].as_f64() > Some(0.2)).await;
    assert!(near(&p.state()["dur"], 11.0) && p.state()["pos"].as_f64() < Some(3.0), "{}", p.state());
    assert_eq!(*host.0.played.lock().unwrap(), [1]);
    p.seek(10.0).await.unwrap();
    wait("跳到結尾前", &|s| s["track"] == 2 && s["pos"].as_f64() > Some(9.9)).await;
    wait("第三首", &|s| s["track"] == 3 && near(&s["dur"], 12.0) && s["pos"].as_f64() > Some(0.1) && s["pos"].as_f64() < Some(2.0)).await;
    assert_eq!(*host.0.played.lock().unwrap(), [1, 2]);
    // 回到前面、換成一般的檔案
    p.goto(1).await.unwrap();
    wait("回到第二首", &|s| s["track"] == 2 && near(&s["dur"], 11.0) && s["pos"].as_f64() > Some(0.1)).await;
    assert!(p.state()["pos"].as_f64() < Some(3.0));
    p.goto(3).await.unwrap();
    wait("一般的檔案", &|s| s["track"] == 4 && near(&s["dur"], 9.0) && s["pos"].as_f64() > Some(0.1)).await;
    assert_eq!(*host.0.played.lock().unwrap(), [1, 2]);
    p.stop().await;
}

/// 每一首的聲音都要播完才換下一首：量實際經過的時間。
#[tokio::test]
async fn nothing_is_lost_between_songs() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let (f, g) = (tmp.path().join("全.flac"), tmp.path().join("單.flac"));
    make(&f, 12.0, 440, &[]);
    make(&g, 2.0, 440, &[]);
    let list = [(1, &f), (2, &f), (3, &f), (4, &g), (5, &f)].map(|(i, p)| (i, (p.to_str().unwrap().to_string(), "flac".to_string())));
    let cuts = HashMap::from([(1, (0.0, Some(2.0))), (2, (2.0, Some(4.0))), (3, (4.0, Some(6.0))), (5, (8.0, Some(10.0)))]);
    let host = Arc::new(Cuts(Songs { list: HashMap::from(list), played: Mutex::default() }, cuts));
    let p = Player::new(mpv, host.clone(), None, true);
    p.start().await.unwrap();
    // 換到第幾個位置時是什麼時候
    let reach = async |i: i64| {
        let end = Instant::now() + Duration::from_secs(10);
        while p.state()["index"] != i || p.state()["pos"].as_f64() <= Some(0.0) {
            assert!(Instant::now() < end, "等不到第 {i} 首：{}", p.state());
            sleep(Duration::from_millis(5)).await;
        }
        Instant::now()
    };
    // 接著播、跳到檔案中間、換成一般的檔案、再跳到檔案中間、同一首重複的前一段
    let queue = vec![1, 2, 3, 5, 4, 2, 1, 4];
    p.play(queue.clone(), 0, false).await.unwrap();
    let mut from = reach(0).await;
    let first = from;
    for i in 1..queue.len() as i64 {
        let now = reach(i).await;
        let took = (now - from).as_secs_f64();
        // 一般的檔案接在後面時，mpv 會早一點換過去，聲音還是接著出來
        assert!((1.5..2.7).contains(&took), "第 {i} 首前面那首播了 {took:.2} 秒");
        from = now;
    }
    // 早換的最後一次補回不來，其他加起來不能少
    let all = (from - first).as_secs_f64();
    assert!((13.4..15.5).contains(&all), "{all:.2}");
    assert_eq!(*host.0.played.lock().unwrap(), queue[..7]);

    // 接著播安排好之後，改了佇列：這一首照樣停在自己的結尾
    host.0.played.lock().unwrap().clear();
    p.play(vec![1, 2], 0, false).await.unwrap();
    let from = reach(0).await;
    sleep(Duration::from_millis(300)).await;
    p.add(vec![4], true).await.unwrap();
    let took = (reach(1).await - from).as_secs_f64();
    assert!(p.state()["track"] == 4 && (1.4..2.6).contains(&took), "{took:.2} {}", p.state());
    // 只重複一首
    p.play(vec![2, 3], 0, false).await.unwrap();
    p.set_repeat("one").await.unwrap();
    reach(0).await;
    sleep(Duration::from_millis(5000)).await;
    assert_eq!((p.state()["index"].clone(), host.0.played.lock().unwrap().iter().filter(|x| **x == 2).count()), (json!(0), 2));
    // 沒有下一首：停在這一首的結尾
    p.set_repeat("off").await.unwrap();
    p.play(vec![2], 0, false).await.unwrap();
    let from = reach(0).await;
    let end = Instant::now() + Duration::from_secs(5);
    while p.state()["playing"] == true {
        assert!(Instant::now() < end, "{}", p.state());
        sleep(Duration::from_millis(10)).await;
    }
    assert!((1.4..2.8).contains(&from.elapsed().as_secs_f64()));
    p.stop().await;
}

/// 整軌裡每一首的增益不同時，換曲後要用自己的；相同時接著播，說明也要換。
#[tokio::test]
async fn gains_inside_one_file() {
    struct Both(Leveled, HashMap<i64, (f64, Option<f64>)>);
    impl Host for Both {
        fn lookup(&self, id: i64) -> Result<(String, String), String> { self.0.lookup(id) }
        fn cut(&self, id: i64) -> Result<Option<(f64, Option<f64>)>, String> { Ok(self.1.get(&id).copied()) }
        fn changed(&self, _: bool) {}
        fn played(&self, id: i64) { self.0.played(id) }
        fn level(&self, at: Around, last: Option<&Level>) -> Option<Level> { self.0.level(at, last) }
        fn filter(&self, d: &str, id: Option<i64>, level: Option<&mut Level>) -> Option<String> { self.0.filter(d, id, level) }
    }
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("全.flac");
    make(&f, 12.0, 440, &[]);
    let list = [1, 2, 3].map(|i| (i, (f.to_str().unwrap().to_string(), "flac".to_string())));
    let gain = HashMap::from([(1, -3.0), (2, -3.0), (3, -7.0)]);
    let host = Leveled { songs: Songs { list: HashMap::from(list), played: Mutex::default() }, on: Mutex::new(true), gain: Mutex::new(gain) };
    let p = Player::new(mpv, Arc::new(Both(host, HashMap::from([(1, (0.0, Some(2.0))), (2, (2.0, Some(4.0))), (3, (4.0, Some(6.0)))]))), None, true);
    p.start().await.unwrap();
    p.play(vec![1, 2, 3], 0, false).await.unwrap();
    for (i, db) in [(0, -3.0), (1, -3.0), (2, -7.0)] {
        let end = Instant::now() + Duration::from_secs(10);
        while !at(i)(&p.state()) {
            assert!(Instant::now() < end, "{}", p.state());
            sleep(Duration::from_millis(10)).await;
        }
        assert!(p.state()["level"]["db"] == db && p.filter().contains(&format!("volume={db:.2}dB")), "{i} {} {}", p.state(), p.filter());
    }
    // 從中間接手：位置是這一首的
    p.take_over(vec![1, 2, 3], 1, 1.0, false, "off", false).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    let s = p.state();
    assert!(s["index"] == 1 && (1.0..1.9).contains(&s["pos"].as_f64().unwrap()), "{s}");
    p.stop().await;
}

/// 整軌裡的歌遇上睡眠定時、播放核心當掉、復原佇列：都以這一首為準，不是整個檔案。
#[tokio::test]
async fn an_image_with_sleep_crash_and_undo() {
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let (f, g) = (tmp.path().join("全.flac"), tmp.path().join("單.flac"));
    make(&f, 24.0, 440, &[]);
    make(&g, 9.0, 440, &[]);
    let list = [(1, &f), (2, &f), (3, &f), (4, &g)].map(|(i, p)| (i, (p.to_str().unwrap().to_string(), "flac".to_string())));
    let cuts = HashMap::from([(1, (0.0, Some(2.0))), (2, (2.0, Some(12.0))), (3, (12.0, Some(14.0)))]);
    let host = Arc::new(Cuts(Songs { list: HashMap::from(list), played: Mutex::default() }, cuts));
    let p = Player::new(mpv, host.clone(), None, true);
    p.start().await.unwrap();
    let wait = async |what: &str, f: &dyn Fn(&Value) -> bool| {
        let end = Instant::now() + Duration::from_secs(12);
        while !f(&p.state()) {
            assert!(Instant::now() < end, "{what}：{}", p.state());
            sleep(Duration::from_millis(10)).await;
        }
    };
    let played = || host.0.played.lock().unwrap().clone();
    // 已經安排好直接接到下一段，才設定「播完這首」：停在這一段的結尾
    p.play(vec![1, 2, 3], 0, false).await.unwrap();
    wait("第一首", &|s| s["track"] == 1 && s["pos"].as_f64() > Some(0.3)).await;
    p.set_sleep(Some(Sleep::Track)).await.unwrap();
    wait("停下", &|s| s["idle"] == true).await;
    sleep(Duration::from_millis(700)).await;
    assert!(p.state()["index"] == 0 && p.state()["idle"] == true && p.sleep().is_none(), "{}", p.state());
    assert_eq!(played(), [1]);

    // 播到第二段中間時核心當掉：自己接回來，位置是這一首的
    p.play(vec![1, 2, 3], 1, false).await.unwrap();
    wait("第二首", &|s| s["track"] == 2 && s["pos"].as_f64() > Some(0.1)).await;
    p.seek(6.0).await.unwrap();
    wait("算過一次", &|s| s["pos"].as_f64() > Some(6.2)).await;
    let _ = p.poke(json!(["quit", 1])).await;
    wait("停住", &|s| s["idle"] == true).await;
    // 停住時改佇列再復原：還是在等，位置沒有跑掉
    let shot = p.shot();
    p.remove(2).await.unwrap();
    p.back(&shot, true).await.unwrap();
    assert_eq!(p.queue(), (vec![1, 2, 3], 1));
    assert!((6.0..7.5).contains(&p.state()["pos"].as_f64().unwrap()), "{}", p.state());
    wait("接回來", &|s| s["idle"] == false && s["track"] == 2 && s["pos"].as_f64().is_some_and(|x| (6.3..9.0).contains(&x))).await;
    assert_eq!(played(), [1, 2]);

    // 換成別的佇列再復原：從這一首的中間接著，不重複計數；播完接到下一段
    let shot = p.shot();
    p.play(vec![4], 0, false).await.unwrap();
    wait("別的", &|s| s["track"] == 4 && s["pos"].as_f64() > Some(0.1)).await;
    p.back(&shot, false).await.unwrap();
    wait("回來", &|s| s["track"] == 2 && s["pos"].as_f64() > Some(shot.pos + 0.2)).await;
    p.seek(9.5).await.unwrap();
    wait("第三首", &|s| s["track"] == 3 && s["pos"].as_f64() > Some(0.1)).await;
    wait("播完", &|s| s["idle"] == true).await;
    assert_eq!(played(), [1, 2, 3]);
    p.stop().await;
}

/// 重開之後停在中間、還沒按播放：改佇列、清空再復原，位置都要留著，而且不能自己出聲。
#[tokio::test]
async fn undo_keeps_a_restored_place() {
    let r = rig!();
    r.p.restore(vec![1, 6, 3], 1);
    r.p.resume_from(&json!({"id": 6, "pos": 5.0, "dur": 9.0, "counted": true}));
    let shot = r.p.shot();
    r.p.remove(0).await.unwrap();
    r.p.back(&shot, true).await.unwrap();
    assert!(r.p.queue() == (vec![1, 6, 3], 1) && r.p.resume()["pos"] == 5.0, "{}", r.p.resume());
    r.p.clear().await.unwrap();
    r.p.back(&shot, false).await.unwrap();
    assert!(r.p.resume()["pos"] == 5.0 && r.p.resume()["counted"] == true && r.state()["playing"] == false, "{} {}", r.p.resume(), r.state());
    r.p.toggle().await.unwrap();
    r.until("從中間", |s| s["track"] == 6 && s["playing"] == true && s["pos"].as_f64() > Some(5.0)).await;
    r.p.stop().await;
}

/// 剛按播放、歌還在載入，就按暫停：要停得下來，不能變成重新播放。
#[tokio::test]
async fn pausing_a_song_that_is_still_loading() {
    let r = rig!();
    for i in 0..16 {
        r.p.clear().await.unwrap();
        r.until("停下", |s| s["idle"] == true).await;
        r.p.play(vec![1], 0, false).await.unwrap();
        if i % 2 == 0 { r.p.toggle().await.unwrap() } else { r.p.set_playing(false).await.unwrap() }
        r.until("載入", |s| s["idle"] == false).await;
        sleep(Duration::from_millis(80)).await;
        assert!(r.state()["playing"] == false && !r.p.playing(), "第 {i} 次：{}", r.state());
    }
    r.p.stop().await;
}

/// 歌還在載入就拉進度：等它載入好再跳過去，不能回報失敗，也不能當作沒這回事。
#[tokio::test]
async fn seeking_a_song_that_is_still_loading() {
    let r = rig!();
    let (mut failed, mut lost) = (vec![], vec![]);
    for i in 0..60 {
        r.p.play(vec![6], 0, false).await.unwrap();
        sleep(Duration::from_micros(i * 400)).await;
        if let Err(e) = r.p.seek(5.0).await { failed.push((i, e)); }
        let end = std::time::Instant::now() + Duration::from_secs(1);
        while r.p.position().0 < 5.0 && std::time::Instant::now() < end { sleep(Duration::from_millis(10)).await; }
        if r.p.position().0 < 5.0 { lost.push(i); }
    }
    r.p.stop().await;
    assert!(failed.is_empty() && lost.is_empty(), "失敗 {failed:?}；沒有跳過去 {lost:?}");
}
