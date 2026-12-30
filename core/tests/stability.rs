//! 輸出裝置消失、被占用，mpv 當掉或沒有回應時，播放要能接回來，或停在原地等使用者。
//!
//! 裝置出問題時，mpv 會重開輸出，失敗就回報「audio output initialization failed」。
//! 這裡把輸出換成寫不進去的檔案，走的是同一條路。
mod common;
use common::make;
use rondo_core::player::{Host, Player, Sleep};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

/// Rondo 被強制結束時，mpv 也要跟著結束，不能留著繼續播。
#[cfg(unix)]
#[test]
fn mpv_ends_with_a_killed_rondo() {
    use std::process::{Command, Stdio};
    let Some(mpv) = common::mpv() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let ps = |args: &[&str]| String::from_utf8(Command::new("ps").args(args).output().unwrap().stdout).unwrap();
    let mut rondo = Command::new(env!("CARGO_BIN_EXE_rondo-tool")).args(["serve", "--port", "0", "--null-audio", "--offline", "--data"]).arg(tmp.path())
        .env("RONDO_MPV", &mpv).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let id = rondo.id().to_string();
    let end = Instant::now() + Duration::from_secs(30);
    let child = loop {
        let all = ps(&["-A", "-o", "pid=,ppid=,args="]);
        let found = all.lines().find_map(|l| {
            let mut w = l.split_whitespace();
            let (pid, parent) = (w.next()?, w.next()?);
            (parent == id && l.contains("--input-ipc-client=fd://0")).then(|| pid.to_string())
        });
        if let Some(pid) = found { break pid }
        assert!(Instant::now() < end, "mpv 沒有啟動：{all}");
        std::thread::sleep(Duration::from_millis(50));
    };
    // 結束了但沒有人收的（Z）也算結束
    let alive = || { let s = ps(&["-o", "stat=", "-p", &child]); !s.trim().is_empty() && !s.trim().starts_with('Z') };
    std::thread::sleep(Duration::from_secs(1));
    assert!(alive(), "Rondo 還在，mpv 不能自己結束");
    rondo.kill().unwrap(); // SIGKILL，來不及做任何事
    rondo.wait().unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while alive() {
        assert!(Instant::now() < end, "mpv 還留著");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Songs {
    list: HashMap<i64, String>,
    played: Mutex<Vec<i64>>,
}

impl Host for Songs {
    fn lookup(&self, id: i64) -> Result<(String, String), String> {
        self.list.get(&id).cloned().map(|p| (p, "flac".into())).ok_or_else(|| "找不到這首歌".into())
    }
    fn changed(&self, _: bool) {}
    fn played(&self, id: i64) {
        self.played.lock().unwrap().push(id);
    }
    fn filter(&self, _: &str, _: Option<i64>, _: Option<&mut rondo_core::loudness::Level>) -> Option<String> {
        Some("volume=-12dB".into())
    }
    fn album(&self, id: i64) -> Option<i64> {
        Some(if id < 3 { 1 } else { 2 })
    }
}

struct Rig {
    p: Arc<Player>,
    songs: Arc<Songs>,
    _dir: tempfile::TempDir,
}

impl Rig {
    /// 1 到 4 各 `secs` 秒；11 到 16 是各種取樣率。
    async fn new(secs: f64) -> Option<Self> {
        let mpv = common::mpv()?;
        let dir = tempfile::tempdir().unwrap();
        let mut list = HashMap::new();
        for i in 1..=4 {
            let f = dir.path().join(format!("{i}.flac"));
            make(&f, secs, i as u32 * 200, &[]);
            list.insert(i, f.to_str().unwrap().to_string());
        }
        for (i, rate) in [44100, 48000, 88200, 96000, 176400, 192000].iter().enumerate() {
            let f = dir.path().join(format!("r{rate}.flac"));
            let ok = std::process::Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i", &format!("sine=f=300:r={rate}:d=20")]).arg(&f).status().unwrap();
            assert!(ok.success());
            list.insert(11 + i as i64, f.to_str().unwrap().to_string());
        }
        let songs = Arc::new(Songs { list, played: Mutex::default() });
        let saved = json!({"volume": 40.0});
        let p = Player::new(mpv, songs.clone(), Some(&saved), true);
        p.start().await.unwrap();
        Some(Self { p, songs, _dir: dir })
    }

    async fn unplug(&self) {
        self.p.poke(json!(["set_property", "ao-pcm-file", format!("{}/沒有/x.wav", self._dir.path().display())])).await.unwrap();
        self.p.poke(json!(["set_property", "ao", "pcm"])).await.unwrap();
    }

    async fn plug(&self) {
        self.p.poke(json!(["set_property", "ao", "null"])).await.unwrap();
    }

    async fn until(&self, what: &str, secs: u64, f: impl Fn(&Value) -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !f(&self.p.state()) {
            assert!(Instant::now() < end, "等不到「{what}」：{}", self.p.state());
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// 接回來之後，音量和濾鏡都要和之前一樣，不能突然變大聲。
    async fn same_loudness(&self) {
        assert_eq!(self.p.poke(json!(["get_property", "volume"])).await.unwrap().as_f64(), Some(40.0));
        let af = self.p.poke(json!(["get_property", "af"])).await.unwrap();
        assert!(af.to_string().contains("volume"), "{af}");
        assert_eq!(self.p.filter(), "volume=-12dB");
    }
}

fn past(i: i64, t: f64) -> impl Fn(&Value) -> bool {
    move |s| s["index"] == i && s["playing"] == true && s["pos"].as_f64().unwrap() > t
}

macro_rules! rig {
    ($secs:expr) => {
        match Rig::new($secs).await { Some(r) => r, None => return }
    };
}

#[tokio::test]
async fn device_comes_back() {
    let r = rig!(20.0);
    r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
    r.until("開始", 15, past(0, 1.0)).await;
    r.unplug().await;
    r.until("停住", 5, |s| s["playing"] == false && !s["error"].is_null()).await;
    sleep(Duration::from_millis(300)).await;
    let s = r.p.state();
    assert_eq!(s["index"], 0, "不能跳到別首：{s}");
    r.plug().await;
    // 位置真的往前走了，錯誤才會清掉
    r.until("從原來的位置接著播", 12, |s| past(0, 1.0)(s) && s["error"].is_null()).await;
    assert!(r.p.state()["pos"].as_f64().unwrap() < 6.0);
    r.same_loudness().await;
    r.p.stop().await;
}

/// 重複全部時最容易空轉：每一首都「載入成功」再失敗。
#[tokio::test]
async fn lost_device_stops_and_waits() {
    let r = rig!(20.0);
    r.p.play(vec![1, 2, 3, 4], 1, false).await.unwrap();
    r.p.set_repeat("all").await.unwrap();
    r.until("開始", 15, past(1, 1.0)).await;
    r.unplug().await;
    r.until("停住", 5, |s| s["playing"] == false && !s["error"].is_null()).await;
    let pos = r.p.state()["pos"].as_f64().unwrap();
    // 按下暫停之後就不再自己試
    r.p.set_playing(false).await.unwrap();
    r.plug().await;
    sleep(Duration::from_secs(3)).await;
    let s = r.p.state();
    assert!(s["playing"] == false && s["index"] == 1 && s["pos"].as_f64() == Some(pos), "{s}");
    // 位置還可以拖，按播放從那裡開始
    r.p.seek(8.0).await.unwrap();
    r.p.toggle().await.unwrap();
    r.until("接著播", 5, past(1, 8.0)).await;
    assert!(r.p.state()["pos"].as_f64().unwrap() < 11.0);
    r.same_loudness().await;
    r.p.stop().await;
}

#[tokio::test]
async fn paused_stays_paused() {
    let r = rig!(20.0);
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("開始", 15, past(0, 0.5)).await;
    r.p.toggle().await.unwrap();
    r.until("暫停", 5, |s| s["playing"] == false).await;
    r.unplug().await;
    r.until("停住", 5, |s| !s["error"].is_null()).await;
    r.plug().await;
    sleep(Duration::from_secs(3)).await;
    assert_eq!(r.p.state()["playing"], false);
    r.p.set_playing(true).await.unwrap();
    r.until("接著播", 5, past(0, 0.5)).await;
    r.p.stop().await;
}

/// 換歌時裝置剛好被別的程式占用。
#[tokio::test]
async fn busy_device_when_changing_songs() {
    let r = rig!(20.0);
    r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
    r.until("開始", 15, past(0, 0.5)).await;
    r.unplug().await;
    r.until("停住", 5, |s| !s["error"].is_null()).await;
    r.p.next().await.unwrap();
    r.until("第二首也打不開", 5, |s| s["index"] == 1 && !s["error"].is_null() && s["playing"] == false).await;
    r.plug().await;
    r.until("第二首接著播", 12, past(1, 0.2)).await;
    assert_eq!(r.p.queue(), (vec![1, 2, 3], 1));
    r.p.stop().await;
}

#[tokio::test]
async fn crash_resumes_where_it_was() {
    let r = rig!(6.0);
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("過半", 15, past(0, 3.2)).await;
    let _ = r.p.poke(json!(["quit", 1])).await;
    r.until("斷線", 5, |s| s["playing"] == false).await;
    r.until("從原來的位置接著播", 15, past(0, 3.2)).await;
    r.same_loudness().await;
    r.until("下一首", 15, past(1, 0.1)).await;
    assert_eq!(*r.songs.played.lock().unwrap(), [1], "同一次播放只算一次");
    r.p.stop().await;
    sleep(Duration::from_secs(2)).await;
    assert_eq!(r.p.state()["playing"], false, "關閉之後不可以又開起來");
}

/// mpv 沒有回應：電腦睡醒後驅動程式卡住時會這樣。
#[cfg(unix)]
#[tokio::test]
async fn hang_is_replaced() {
    let r = rig!(40.0);
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("開始", 15, past(0, 1.0)).await;
    let pid = r.p.poke(json!(["get_property", "pid"])).await.unwrap();
    assert!(std::process::Command::new("kill").args(["-STOP", &pid.to_string()]).status().unwrap().success());
    r.until("發現停住了", 25, |s| !s["error"].is_null()).await;
    r.until("接著播", 15, past(0, 1.0)).await;
    assert_ne!(r.p.poke(json!(["get_property", "pid"])).await.unwrap(), pid);
    r.same_loudness().await;
    r.p.stop().await;
}

#[tokio::test]
async fn quick_changes_of_sample_rate() {
    let r = rig!(2.0);
    let ids: Vec<i64> = (11..17).chain((11..17).rev()).collect();
    r.p.play(ids.clone(), 0, false).await.unwrap();
    for i in 1..ids.len() as i64 {
        r.p.goto(i).await.unwrap();
        sleep(Duration::from_millis(60)).await;
    }
    r.until("最後一首", 15, past(11, 0.2)).await;
    let s = r.p.state();
    assert!(s["error"].is_null() && s["out"]["in"]["samplerate"] == 44100, "{s}");
    // 每一首都停在自己的取樣率
    for (i, rate) in [44100, 48000, 88200, 96000, 176400, 192000].iter().enumerate() {
        r.p.goto(i as i64).await.unwrap();
        r.until("取樣率", 10, |s| past(i as i64, 0.1)(s) && s["out"]["out"]["samplerate"] == *rate).await;
    }
    r.same_loudness().await;
    r.p.stop().await;
}

// ---------- 睡眠定時 ----------

#[tokio::test]
async fn sleep_after_this_track() {
    let r = rig!(2.0);
    r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
    r.until("開始", 15, past(0, 0.3)).await;
    r.p.set_sleep(Some(Sleep::Track)).await.unwrap();
    assert!(!r.p.ending(), "自動播放不可以接");
    r.until("停下來", 10, |s| s["idle"] == true && s["sleep"].is_null()).await;
    assert_eq!(r.p.state()["index"], 0);
    // 電台晚到的歌只排進佇列，不會出聲
    r.p.extend(vec![4], || true).await.unwrap();
    sleep(Duration::from_millis(500)).await;
    assert_eq!((r.p.playing(), r.p.ending()), (false, false));
    r.p.toggle().await.unwrap();
    r.until("之後照常播下一首", 5, past(1, 0.1)).await;
    r.p.stop().await;
}

#[tokio::test]
async fn sleep_after_this_album() {
    let r = rig!(2.0);
    r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
    r.p.set_repeat("all").await.unwrap();
    r.p.set_sleep(Some(Sleep::Album)).await.unwrap();
    r.until("同一張的下一首", 10, past(1, 0.1)).await;
    r.until("停下來", 10, |s| s["idle"] == true && s["sleep"].is_null()).await;
    assert_eq!(r.p.state()["index"], 1);
    r.p.stop().await;
}

#[tokio::test]
async fn sleep_by_time_and_cancel() {
    let r = rig!(20.0);
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("開始", 15, past(0, 0.3)).await;
    r.p.set_sleep(Some(Sleep::At(Instant::now()))).await.unwrap();
    r.p.set_sleep(None).await.unwrap();
    r.p.doze().await;
    assert!(r.p.playing(), "取消後照常播");
    r.p.set_sleep(Some(Sleep::At(Instant::now() + Duration::from_secs(60)))).await.unwrap();
    r.p.doze().await;
    assert!(r.p.playing() && r.p.state()["sleep"]["left"].as_f64().unwrap() > 55.0);
    // 等裝置回來的時候到了時間，就不再接著播
    r.unplug().await;
    r.until("停住", 5, |s| !s["error"].is_null()).await;
    r.p.set_sleep(Some(Sleep::At(Instant::now()))).await.unwrap();
    r.p.doze().await;
    r.plug().await;
    sleep(Duration::from_secs(3)).await;
    let s = r.p.state();
    assert!(s["playing"] == false && s["sleep"].is_null(), "{s}");
    r.p.toggle().await.unwrap();
    r.until("之後照常播", 5, past(0, 0.5)).await;
    r.p.set_sleep(Some(Sleep::At(Instant::now()))).await.unwrap();
    r.p.doze().await;
    r.until("暫停", 5, |s| s["playing"] == false && s["idle"] == false).await;
    r.p.stop().await;
}

/// 等裝置回來的時候改設定，不能打斷接回，也不能換到別首。
#[tokio::test]
async fn settings_changed_while_waiting() {
    let r = rig!(20.0);
    r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
    r.until("開始", 15, past(0, 1.0)).await;
    r.unplug().await;
    r.until("停住", 5, |s| s["playing"] == false && !s["error"].is_null()).await;
    r.p.refilter().await.unwrap();
    r.p.set_repeat("all").await.unwrap();
    r.p.set_sleep(Some(Sleep::Album)).await.unwrap();
    assert_eq!(r.p.state()["index"], 0);
    r.plug().await;
    r.until("從原來的位置接著播", 16, |s| past(0, 1.0)(s) && s["error"].is_null()).await;
    assert!(r.p.state()["pos"].as_f64().unwrap() < 6.0);
    r.same_loudness().await;
    r.p.stop().await;
}

/// 「播完這首」說的那首已經不在了：清空佇列（包括移到手機）之後再播別的，不能播一首就停。
#[tokio::test]
async fn clearing_the_queue_ends_sleep_after_this() {
    let r = rig!(3.0);
    for to in [Sleep::Track, Sleep::Album] {
        r.p.play(vec![1, 2], 0, false).await.unwrap();
        r.p.set_sleep(Some(to)).await.unwrap();
        r.p.clear().await.unwrap();
        assert_eq!(r.p.state()["sleep"], Value::Null, "{to:?}");
    }
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("接著播第二首", 10, past(1, 0.2)).await;
    // 指定時間的不受影響
    r.p.set_sleep(Some(Sleep::At(Instant::now() + Duration::from_secs(600)))).await.unwrap();
    r.p.clear().await.unwrap();
    assert_eq!(r.p.state()["sleep"]["mode"], "time");
    r.p.stop().await;
}

/// 檔頭好好的、裡面沒有聲音：mpv 先說載入成功再說失敗。重複播放時要停下來，不能一直空轉。
#[tokio::test]
async fn files_without_sound_do_not_spin() {
    let mut r = rig!(1.0);
    let whole = std::fs::read(&r.songs.list[&1]).unwrap();
    // 只留檔頭：每一段前面是種類（最高位元表示最後一段）與長度
    let mut at = 4;
    while { let last = whole[at] & 128 != 0; at += 4 + usize::from(whole[at + 2]) * 256 + usize::from(whole[at + 3]); !last } {}
    let f = r._dir.path().join("空.flac");
    std::fs::write(&f, &whole[..at]).unwrap();
    let list = (1..=3).map(|i| (i, f.to_str().unwrap().to_string())).collect();
    r.songs = Arc::new(Songs { list, played: Mutex::default() });
    r.p.stop().await;
    r.p = Player::new(common::mpv().unwrap(), r.songs.clone(), None, true);
    r.p.start().await.unwrap();
    r.p.set_repeat("all").await.unwrap();
    r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
    sleep(Duration::from_secs(3)).await;
    let s = r.p.state();
    assert!(s["playing"] == false && s["error"] == "檔案裡沒有聲音" && !r.p.playing(), "{s}");
    sleep(Duration::from_millis(500)).await;
    assert_eq!(r.p.state()["index"], s["index"]);
    r.p.stop().await;
}

/// 佇列裡有查不到的歌（剛被刪掉、音樂庫正在更新）：換到它時跳過，不能說在播它，卻繼續播原本那首。
#[tokio::test]
async fn songs_that_cannot_be_found_are_passed_over() {
    let r = rig!(2.0);
    r.p.play(vec![1, 99, 2], 0, false).await.unwrap();
    r.until("開始", 10, past(0, 0.3)).await;
    r.p.set_playing(false).await.unwrap();
    let _ = r.p.goto(1).await;
    r.until("換到後面那首", 5, past(2, 0.1)).await;
    let path = r.p.poke(json!(["get_property", "path"])).await.unwrap();
    assert_eq!(path.as_str(), Some(r.songs.list[&2].as_str()));
    // 自己播到那裡時也一樣，不能停在前一首
    r.p.goto(0).await.unwrap();
    r.until("接著播", 8, past(2, 0.1)).await;
    r.p.stop().await;
}

/// 剛開機時 mpv 很久才準備好：畫面先出來，按下的播放等它好了就開始；還在等的時候也能馬上離開。
#[cfg(unix)]
#[tokio::test]
async fn a_slow_start_is_not_a_failure() {
    use std::os::unix::fs::PermissionsExt;
    let Some(r) = Rig::new(3.0).await else { return };
    let dir = tempfile::tempdir().unwrap();
    let fake = |name: &str, text: String| {
        let f = dir.path().join(name);
        std::fs::write(&f, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        Player::new(f, r.songs.clone(), None, true)
    };
    let late = fake("late", format!("sleep 12\nexec '{}' \"$@\"", common::mpv().unwrap().display()));
    let began = Instant::now();
    late.begin();
    late.set_fine(true).await.unwrap();
    assert!(began.elapsed() > Duration::from_secs(12), "正在啟動時改的設定要等它好了再改");
    assert_eq!(late.poke(serde_json::json!(["get_property", "audio-resample-cutoff"])).await.unwrap(), 0.95);
    late.play(vec![1, 2], 0, false).await.unwrap();
    assert!(began.elapsed() > Duration::from_secs(12));
    let end = Instant::now() + Duration::from_secs(5);
    while late.state()["pos"].as_f64().unwrap_or(0.0) < 0.3 {
        assert!(Instant::now() < end && late.state()["error"].is_null(), "{}", late.state());
        sleep(Duration::from_millis(20)).await;
    }
    late.stop().await;

    let never = fake("never", "exec sleep 100".into());
    never.begin();
    sleep(Duration::from_millis(100)).await;
    let began = Instant::now();
    never.stop().await;
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());

    let bad = fake("bad", "exit 1".into());
    let began = Instant::now();
    bad.begin();
    assert_eq!(bad.broken().await, "無法連上 mpv");
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    r.p.stop().await;
}
