//! 播到網路播放機：稽核找到的特殊時機。時間設定是真的預設值，或整份等比例縮短。
use lumin::fake::{wav, Config, Fake, Files, Like, Other};
use lumin::Transport;
use rondo_core::player::far::{Later, Miss, Song, Source};
use rondo_core::player::{Host, Player};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

struct Shop {
    files: Files,
    /// 歌曲編號 -> 幾秒、內容
    songs: Mutex<HashMap<i64, (f64, Vec<u8>)>>,
    open: AtomicBool,
    /// 資料夾連不到；`Some(true)` 是檢查到一半剛好回來，這一次會說成這首壞了
    folder: Mutex<Option<bool>>,
}

impl Shop {
    fn new(n: i64, seconds: f64) -> Arc<Self> {
        let s = Self { files: Files::start(Ipv4Addr::LOCALHOST).unwrap(), songs: Mutex::default(), open: AtomicBool::new(false), folder: Mutex::default() };
        (1..=n).for_each(|i| s.put(i, seconds));
        Arc::new(s)
    }

    fn put(&self, id: i64, seconds: f64) {
        self.songs.lock().unwrap().insert(id, (seconds, wav(seconds, 100, 3.0 + (id % 40) as f64)));
    }
}

impl Source for Shop {
    fn open(&self, _: IpAddr, _: Vec<String>) -> Later<'_, Result<(), String>> {
        self.open.store(true, SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn close(&self) {
        self.open.store(false, SeqCst);
    }
    fn base(&self) -> Option<String> {
        let u = self.files.put("x", "", vec![]);
        self.open.load(SeqCst).then(|| u.trim_end_matches("/x").to_string())
    }
    fn song(&self, id: i64) -> Later<'_, Result<Song, Miss>> {
        Box::pin(async move {
            let folder = &mut *self.folder.lock().unwrap();
            match folder {
                Some(false) => return Err(Miss::Gone("連不到這個資料夾".into())),
                Some(true) => {
                    *folder = None;
                    return Err(Miss::Bad("找不到這個檔案".into()));
                }
                None => {}
            }
            let Some((seconds, bytes)) = self.songs.lock().unwrap().get(&id).cloned() else { return Err(Miss::Bad("找不到這首歌".into())) };
            let url = self.files.put(&format!("{id}.wav"), "audio/wav", bytes);
            let track = lumin::Track { url, mime: "audio/wav".into(), title: format!("曲{id}"), seconds: Some(seconds), ..Default::default() };
            Ok(Song { track, sent: json!({}) })
        })
    }
    fn asked(&self) -> Option<u64> {
        Some(self.files.served().len() as u64)
    }
    fn whose(&self, url: &str) -> Option<i64> {
        url.rsplit('/').next()?.strip_suffix(".wav")?.parse().ok()
    }
    fn awake(&self, _: bool) {}
}

struct Home {
    shop: Arc<Shop>,
    played: Mutex<Vec<i64>>,
    /// 上次記進播放紀錄是幾秒前
    heard: Mutex<Option<f64>>,
}

impl Host for Home {
    fn lookup(&self, _: i64) -> Result<(String, String), String> {
        Err("這裡不會用到".into())
    }
    fn changed(&self, _: bool) {}
    fn heard(&self, _: i64) -> Option<f64> {
        *self.heard.lock().unwrap()
    }
    fn played(&self, id: i64) {
        self.played.lock().unwrap().push(id);
    }
    fn album(&self, id: i64) -> Option<i64> {
        Some(id / 10)
    }
    fn source(&self) -> Option<Arc<dyn Source>> {
        Some(self.shop.clone())
    }
}

struct Kit {
    p: Arc<Player>,
    fake: Fake,
    shop: Arc<Shop>,
    home: Arc<Home>,
}

impl Kit {
    /// `x` 是時間倍率；時間設定是真的預設值除以 `x`（1 就是完全照預設）。
    async fn new(like: Like, x: f64, lag_s: f64, n: i64, seconds: f64) -> Self {
        let d = |s: f64| Duration::from_secs_f64(s / x);
        let fake = Fake::start(Config { like, lag: d(lag_s), speed: x, keep: false, ..Config::default() }).unwrap();
        let shop = Shop::new(n, seconds);
        let home = Arc::new(Home { shop: shop.clone(), played: Mutex::default(), heard: Mutex::default() });
        let p = Player::new("沒有這個程式".into(), home.clone(), None, true);
        p.far.pace(|c| {
            (c.rate, c.remote, c.search) = (x, fake.remote(), fake.search());
            if x != 1.0 {
                (c.tick, c.lag, c.grace, c.late, c.hope) = (d(1.0), d(2.0), d(6.0), d(600.0), d(45.0));
                c.back = [d(0.3), d(1.0), d(2.0), d(4.0), d(8.0), d(15.0)];
            }
        });
        p.far.add(&fake.url()).await.unwrap();
        p.set_output(Some(format!("lumin/{}", fake.udn())), None, false).await.unwrap();
        let k = Self { p, fake, shop, home };
        k.until(30, "連上", |s| s["far"]["link"] == "on").await;
        k
    }

    fn state(&self) -> Value {
        self.p.state()
    }

    fn played(&self) -> Vec<i64> {
        self.home.played.lock().unwrap().clone()
    }

    fn events(&self) -> Vec<(&'static str, i64, f64)> {
        self.p.far.log().iter().map(|e| (e.kind, e.nth, e.n)).collect()
    }

    fn heard(&self) -> Vec<(i64, bool, f64)> {
        self.fake.played().iter().map(|p| (self.shop.whose(&p.uri).unwrap_or(0), p.ended, (p.seconds * 10.0).round() / 10.0)).collect()
    }

    async fn until(&self, secs: u64, what: &str, f: impl Fn(&Value) -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !f(&self.state()) {
            assert!(Instant::now() < end, "等不到「{what}」：{}，已算 {:?}，播放機 {:?}，紀錄 {:?}", self.state(), self.played(), self.fake.now(), self.events());
            sleep(ms(5)).await;
        }
    }
}

const BOTH: [Like; 2] = Like::ALL;

/// 有人在播放機的 App 連按下一首：換到的每一首都還沒開始就又換掉，不是播不了，不能把音樂停掉。
#[tokio::test]
async fn skipping_on_the_player_is_not_failing() {
    for (like, gap) in BOTH.into_iter().flat_map(|l| [(l, 700), (l, 300)]) {
        let r = Kit::new(like, 1.0, 0.0, 30, 120.0).await;
        r.p.play((1..=30).collect(), 0, false).await.unwrap();
        r.until(30, "第一首", |s| s["playing"] == true && s["pos"].as_f64().unwrap() >= 2.0).await;
        r.until(30, "清單補滿", |_| r.fake.uris().len() == 30).await;
        sleep(Duration::from_secs(2)).await;
        // 換歌後約 0.7 秒才說得出長度
        r.shop.files.limit(Some(6000));
        for _ in 0..9 {
            let now = r.fake.now();
            let at = now.ids.iter().position(|i| Some(*i) == now.id).unwrap();
            r.fake.others(Other::Play(now.ids[at + 1]));
            sleep(ms(gap)).await;
        }
        sleep(Duration::from_secs(4)).await;
        let s = r.state();
        assert!(s["playing"] == true && s["index"] == 9 && r.fake.now().transport == Transport::Playing, "{like:?} {gap} {s} {:?}", r.events());
        assert!(r.events().iter().all(|e| e.0 != "failed" && e.0 != "gaveup"), "{like:?} {:?}", r.events());
        r.p.stop().await;
    }
}

/// 有人在播放機那邊開了隨機：換歌時跳過好幾首，不是播不了。
#[tokio::test]
async fn shuffle_on_the_player_is_not_failing() {
    for like in BOTH {
        for _ in 0..3 {
            let r = Kit::new(like, 20.0, 0.0, 40, 60.0).await;
            r.p.play((1..=40).collect(), 0, false).await.unwrap();
            r.until(30, "清單補滿", |s| r.fake.uris().len() == 40 && s["pos"].as_f64().unwrap() > 1.0).await;
            r.fake.player().await.unwrap().set_shuffle(true).await.unwrap();
            r.until(30, "換了", |s| s["index"].as_i64().unwrap() > 0).await;
            sleep(ms(600)).await;
            assert!(r.state()["playing"] == true && r.fake.now().transport == Transport::Playing, "{like:?} {} {:?}", r.state(), r.events());
            assert!(r.events().iter().all(|e| e.0 != "failed" && e.0 != "gaveup"), "{like:?} {:?}", r.events());
            r.p.stop().await;
        }
    }
}

/// 資料夾剛好在檢查到一半時回來：等著的那一首照播，不能跳過。
#[tokio::test]
async fn a_folder_back_in_the_middle_of_a_check() {
    for like in BOTH {
        let r = Kit::new(like, 20.0, 0.0, 3, 60.0).await;
        *r.shop.folder.lock().unwrap() = Some(false);
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.until(30, "等資料夾", |s| s["far"]["why"] == "folder").await;
        *r.shop.folder.lock().unwrap() = Some(true);
        r.until(30, "在播", |s| s["pos"].as_f64().unwrap() > 1.0).await;
        assert!(r.state()["index"] == 0 && r.events().iter().all(|e| e.0 != "failed"), "{like:?} {} {:?}", r.state(), r.events());
        r.p.stop().await;
    }
}

/// 播放機剛自己換到下一首、還沒問到的那一秒內插播：插播的接著播，不會被跳過。
#[tokio::test]
async fn play_next_just_after_the_song_changed() {
    for like in BOTH {
        let r = Kit::new(like, 1.0, 0.0, 9, 8.0).await;
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.until(30, "第一首", |s| s["playing"] == true && s["pos"].as_f64().unwrap() > 1.0).await;
        assert!(r.fake.until(Duration::from_secs(40), |n| r.shop.whose(&n.uri) == Some(2)).await);
        r.p.add(vec![9], true).await.unwrap();
        r.until(60, "播完", |s| s["idle"] == true && s["playing"] == false).await;
        assert_eq!(r.heard().iter().map(|h| (h.0, h.1)).collect::<Vec<_>>(), [(1, true), (2, true), (9, true), (3, true)], "{like:?} {:?}", r.events());
        assert_eq!((r.played(), r.p.queue().0), (vec![1, 2, 9, 3], vec![1, 2, 9, 3]), "{like:?}");
        assert!(r.events().iter().all(|e| e.0 != "failed"), "{like:?} {:?}", r.events());
        r.p.stop().await;
    }
}

/// 同樣那一秒內按「上一首」（回到這首開頭）又拿掉下一首：回到畫面上的那首，不會整個停下來。
#[tokio::test]
async fn restart_and_remove_just_after_the_song_changed() {
    for like in BOTH {
        let r = Kit::new(like, 1.0, 0.0, 9, 9.0).await;
        r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
        r.until(30, "第一首", |s| s["playing"] == true && s["pos"].as_f64().unwrap() > 1.0).await;
        assert!(r.fake.until(Duration::from_secs(40), |n| r.shop.whose(&n.uri) == Some(2)).await);
        r.p.prev().await.unwrap();
        r.p.remove(1).await.unwrap();
        r.until(10, "回到第一首", |s| r.shop.whose(&r.fake.now().uri) == Some(1) && r.fake.now().transport == Transport::Playing && s["index"] == 0).await;
        r.until(30, "接著播第三首", |s| s["index"] == 1 && s["track"] == 3 && s["pos"].as_f64().unwrap() > 1.0).await;
        assert_eq!(r.p.queue().0, [1, 3, 4], "{like:?} {:?}", r.events());
        r.p.stop().await;
    }
}

/// 單曲循環剛繞回開頭就關掉循環：這一遍照樣播完才停。
#[tokio::test]
async fn repeat_off_just_after_it_went_round() {
    for like in BOTH {
        let r = Kit::new(like, 1.0, 0.0, 2, 8.0).await;
        r.p.play(vec![1], 0, false).await.unwrap();
        r.p.set_repeat("one").await.unwrap();
        r.until(30, "清單補滿", |s| r.fake.uris().len() > 5 && s["pos"].as_f64().unwrap() > 1.0).await;
        let first = r.fake.now().id;
        assert!(r.fake.until(Duration::from_secs(40), |n| n.id != first).await);
        r.p.set_repeat("off").await.unwrap();
        r.until(30, "播完", |s| s["idle"] == true).await;
        assert!(r.heard().len() == 2 && r.heard().iter().all(|h| h.1), "{like:?} {:?} {:?}", r.heard(), r.events());
        assert_eq!(r.played(), [1, 1]);
        r.p.stop().await;
    }
}

/// 切走時播放機連不到，它重開之後別人開始用：編號和我們的一樣，也不能去停別人的音樂。
#[tokio::test]
async fn leaving_does_not_stop_someone_elses_song() {
    for like in BOTH {
        let r = Kit::new(like, 1.0, 0.0, 3, 300.0).await;
        r.p.far.pace(|x| x.lag = ms(300));
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.until(30, "第一首", |s| s["playing"] == true && s["pos"].as_f64().unwrap() > 1.0).await;
        let other = Fake::start(Config { like, ..Config::default() }).unwrap();
        r.p.far.add(&other.url()).await.unwrap();
        r.fake.refuse(Duration::from_secs(3));
        r.p.set_output(Some(format!("lumin/{}", other.udn())), None, false).await.unwrap();
        r.fake.reboot(Duration::from_secs(2), false);
        let url = r.shop.files.put("別人的", "audio/wav", wav(200.0, 100, 9.0));
        r.fake.others(Other::Add { uri: url, didl: String::new() });
        r.fake.others(Other::Play(1));
        r.fake.forget();
        sleep(Duration::from_secs(6)).await;
        assert!(r.fake.now().transport == Transport::Playing && r.fake.count("Stop") == 0, "{like:?} {:?}", r.fake.now());
        r.p.stop().await;
    }
}

/// 正在播別人插進來的歌時關掉 Rondo：那首照播。
#[tokio::test]
async fn quitting_leaves_a_guest_playing() {
    for like in BOTH {
        let r = Kit::new(like, 1.0, 0.0, 3, 300.0).await;
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.until(30, "第一首", |s| s["playing"] == true && s["pos"].as_f64().unwrap() > 1.0).await;
        let url = r.shop.files.put("別人的", "audio/wav", wav(200.0, 100, 9.0));
        r.fake.others(Other::Add { uri: url, didl: String::new() });
        r.fake.others(Other::Play(*r.fake.now().ids.last().unwrap()));
        r.until(30, "別人的", |s| s["far"]["guest"].is_object()).await;
        let t = Instant::now();
        r.p.stop().await;
        assert!(t.elapsed() < ms(1500), "不必等");
        sleep(ms(500)).await;
        assert!(r.fake.now().transport == Transport::Playing && r.fake.count("Stop") == 0, "{like:?} {:?}", r.fake.now());
    }
}

/// Rondo 當掉再開，認回正在播的清單：那首已經過半的補算一次；當掉前算過的不再算。
#[tokio::test]
async fn a_song_past_half_counts_after_a_restart() {
    for like in BOTH {
        for (ago, want) in [(None, vec![1]), (Some(3000.0), vec![1]), (Some(1.0), vec![])] {
            let r = Kit::new(like, 1.0, 0.0, 3, 100.0).await;
            r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
            r.until(30, "第一首", |s| s["playing"] == true && s["pos"].as_f64().unwrap() > 1.0).await;
            r.until(30, "清單補滿", |_| r.fake.uris().len() == 3).await;
            let home = Arc::new(Home { shop: r.shop.clone(), played: Mutex::default(), heard: Mutex::new(ago) });
            r.fake.others(Other::Seek(60));
            let q = Player::new("沒有這個程式".into(), home.clone(), None, true);
            q.far.pace(|c| (c.remote, c.search) = (r.fake.remote(), r.fake.search()));
            q.restore(vec![1, 2, 3], 0);
            q.far.add(&r.fake.url()).await.unwrap();
            q.set_output(Some(format!("lumin/{}", r.fake.udn())), None, false).await.unwrap();
            let end = Instant::now() + Duration::from_secs(10);
            while q.state()["playing"] != true {
                assert!(Instant::now() < end, "{like:?} 沒有認回來 {}", q.state());
                sleep(ms(5)).await;
            }
            sleep(ms(2500)).await;
            assert_eq!(*home.played.lock().unwrap(), want, "{like:?} {ago:?}");
            q.stop().await;
            r.p.stop().await;
        }
    }
}

/// 播放機照播、只是連不到，整份播完才接回來：中間播完的每一首都要算，也不會說重開過。
#[tokio::test]
async fn a_list_that_ended_while_away_is_all_counted() {
    for like in BOTH {
        let r = Kit::new(like, 20.0, 0.0, 5, 40.0).await;
        r.p.play((1..=5).collect(), 0, false).await.unwrap();
        r.until(30, "清單補滿", |s| r.fake.uris().len() == 5 && s["pos"].as_f64().unwrap() > 5.0).await;
        r.fake.refuse(Duration::from_secs(12));
        r.until(60, "接回", |_| r.events().iter().any(|e| e.0 == "back")).await;
        r.until(30, "播完", |s| s["idle"] == true).await;
        sleep(ms(500)).await;
        let s = r.state();
        assert_eq!((r.played(), s["index"].as_i64(), s["far"]["why"].clone()), (vec![1, 2, 3, 4, 5], Some(4), Value::Null), "{like:?} {s} {:?}", r.events());
        assert!(s["playing"] == false && r.fake.now().transport == Transport::Stopped);
        assert_eq!(r.heard().len(), 5, "{like:?} 播過的不再播一次 {:?}", r.heard());
        // 斷線時自己停在中間的不亂算
        r.fake.faults(|f| f.halt = Some(lumin::fake::Halt::Start));
        r.p.play((1..=5).collect(), 0, false).await.unwrap();
        r.until(30, "清單補滿", |s| r.fake.uris().len() == 5 && s["pos"].as_f64().unwrap() > 5.0).await;
        r.fake.refuse(Duration::from_secs(4));
        let n = r.events().iter().filter(|e| e.0 == "back").count();
        r.until(60, "接回", |_| r.events().iter().filter(|e| e.0 == "back").count() > n).await;
        r.until(30, "接下一首", |s| s["index"] == 1).await;
        assert_eq!(r.played(), [1, 2, 3, 4, 5, 1], "{like:?} {:?}", r.events());
        r.p.stop().await;
    }
}

/// 檔案斷了一下子（資料夾、網路閃一下）：播放機一口氣跳過好幾首，我們看到時檔案已經回來了。
/// 要回到沒播到的那一首，不能當成連續播不了而停下，也不能少好幾首。
#[tokio::test]
async fn a_blink_does_not_lose_songs() {
    for like in BOTH {
        for (n, mid) in [(12, false), (12, true), (4, true)] {
            let r = Kit::new(like, 10.0, 0.0, n, 30.0).await;
            let put = |on: bool| (1..=n).for_each(|i| if on { drop(r.shop.files.put(&format!("{i}.wav"), "audio/wav", r.shop.songs.lock().unwrap()[&i].1.clone())) } else { r.shop.files.remove(&format!("{i}.wav")) });
            r.p.play((1..=n).collect(), 0, false).await.unwrap();
            r.until(30, "清單補滿", |s| r.fake.uris().len() == n as usize && s["pos"].as_f64().unwrap() > 4.0).await;
            // 看狀態剛好在這中間
            r.fake.faults(|f| f.slow = ms(50));
            put(false);
            if mid {
                // 正在播的也要重新拿：跳到別的地方
                r.fake.others(Other::Play(r.fake.now().ids[0]));
            } else {
                r.fake.others(Other::Seek(29));
            }
            let from = r.fake.now().id;
            assert!(r.fake.until(Duration::from_secs(20), |x| x.id != from && (x.transport == Transport::Stopped || x.ids.iter().position(|i| Some(*i) == x.id).unwrap_or(0) > 6)).await, "{like:?} {:?}", r.fake.now());
            put(true);
            r.fake.faults(|f| f.slow = ms(0));
            r.until(90, "播完", |s| s["idle"] == true).await;
            let s = r.state();
            assert!(s["index"] == n - 1 && s["far"]["why"].is_null(), "{like:?} {n} {mid} {s} {:?}", r.events());
            let heard: Vec<i64> = r.heard().iter().filter(|h| h.1).map(|h| h.0).collect();
            assert_eq!(heard, (1..=n).collect::<Vec<_>>(), "{like:?} {n} {mid} {:?}", r.events());
            r.p.stop().await;
        }
    }
}

/// 狀態慢一秒的播放機：真的換到下一首了我們還不知道，這時拉回開頭又拿掉下一首。
/// 它停下來是因為正在播的被我們刪掉，不是有人按停，要自己接著播。
#[tokio::test]
async fn deleting_what_a_late_player_is_playing() {
    let r = Kit::new(Like::Upmpdcli, 1.0, 1.0, 5, 9.0).await;
    for _ in 0..2 {
        r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
        r.until(30, "第一首", |s| s["playing"] == true && s["index"] == 0 && s["pos"].as_f64().unwrap() > 3.0).await;
        assert!(r.fake.until(Duration::from_secs(40), |n| r.shop.whose(&n.uri) == Some(2)).await);
        r.p.seek(0.0).await.unwrap();
        r.p.remove(1).await.unwrap();
        r.until(20, "接著播", |s| s["index"] == 0 && s["pos"].as_f64().unwrap() > 1.0 && r.shop.whose(&r.fake.now().uri) == Some(1) && r.fake.now().transport == Transport::Playing).await;
        assert!(r.events().iter().all(|e| e.0 != "stopped"), "{:?}", r.events());
    }
    r.p.stop().await;
}

/// 有人在播放機的 App 直接點清單很後面的一首，不管這首播到一半還是剛播完：照他的，不能拉回來。
#[tokio::test]
async fn picking_a_song_far_down_the_list_stays_there() {
    for like in BOTH {
        for end in [false, true] {
            let r = Kit::new(like, 10.0, 0.0, 30, 60.0).await;
            r.p.play((1..=30).collect(), 0, false).await.unwrap();
            r.until(30, "清單補滿", |s| r.fake.uris().len() == 30 && s["pos"].as_f64().unwrap() > 5.0).await;
            if end {
                r.fake.others(Other::Seek(58));
                r.until(30, "快播完", |s| s["pos"].as_f64().unwrap() >= 58.0).await;
                assert!(r.fake.until(Duration::from_secs(5), |n| r.shop.whose(&n.uri) == Some(2)).await);
            }
            r.fake.others(Other::Play(*r.fake.now().ids.last().unwrap() - 9));
            r.until(20, "換過去", |s| s["index"] == 20 && s["pos"].as_f64().unwrap() > 5.0).await;
            assert!(r.shop.whose(&r.fake.now().uri) == Some(21) && r.events().iter().all(|e| e.0 != "resume" && e.0 != "failed"), "{like:?} {end} {:?}", r.events());
            r.p.stop().await;
        }
    }
}

/// 別人清掉清單又切到別的來源，還沒看到就按了播放：清單空了也不能先說停了，照按的播。
#[tokio::test]
async fn play_right_after_others_took_it() {
    for like in BOTH {
        let r = Kit::new(like, 1.0, 0.0, 3, 300.0).await;
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.until(30, "第一首", |s| s["playing"] == true && s["pos"].as_f64().unwrap() > 1.0).await;
        r.fake.others(Other::Clear);
        r.fake.others(Other::Source(1));
        r.p.goto(1).await.unwrap();
        let end = Instant::now() + Duration::from_secs(7);
        while Instant::now() < end {
            assert!(r.state()["playing"] == true, "{like:?} {} {:?}", r.state(), r.events());
            sleep(ms(5)).await;
        }
        assert_eq!(r.shop.whose(&r.fake.now().uri), Some(2));
        r.p.stop().await;
    }
}

/// 播放機和檔案一起斷了一陣子（電腦的網路閃一下），它自己一路跳過去；接回來時檔案也回來了：從沒播到的那首接，不能少好幾首。
#[tokio::test]
async fn skipping_ahead_while_away_is_undone() {
    // 另一種拿不到下一首就停住，不會跳
    for like in [Like::OpenHome] {
        let n = 30;
        let r = Kit::new(like, 20.0, 0.0, n, 60.0).await;
        let put = |on: bool| (1..=n).for_each(|i| if on { drop(r.shop.files.put(&format!("{i}.wav"), "audio/wav", r.shop.songs.lock().unwrap()[&i].1.clone())) } else { r.shop.files.remove(&format!("{i}.wav")) });
        r.p.play((1..=n).collect(), 0, false).await.unwrap();
        r.until(30, "清單補滿", |s| r.fake.uris().len() == n as usize && s["pos"].as_f64().unwrap() > 4.0).await;
        r.fake.others(Other::Seek(45));
        r.until(30, "快播完", |s| s["pos"].as_f64().unwrap() >= 45.0).await;
        r.fake.refuse(ms(2200));
        put(false);
        assert!(r.fake.until(ms(2000), |x| x.transport == Transport::Playing && r.shop.whose(&x.uri) == Some(2)).await);
        // 後面的都拿不到，到第二十首才又拿得到
        (20..=n).for_each(|i| drop(r.shop.files.put(&format!("{i}.wav"), "audio/wav", r.shop.songs.lock().unwrap()[&i].1.clone())));
        r.fake.others(Other::Seek(59));
        assert!(r.fake.until(ms(2000), |x| r.shop.whose(&x.uri) == Some(20)).await, "{like:?} {:?}", r.fake.now());
        put(true);
        r.until(120, "接著播第三首", |s| s["track"] == 3 && s["pos"].as_f64().unwrap() > 1.0 && r.shop.whose(&r.fake.now().uri) == Some(3)).await;
        r.p.stop().await;
    }
}

/// 暫停著的時候播放機重開，連不到時拉回開頭、按了繼續：接回來就播，畫面不會先說停了。
#[tokio::test]
async fn resuming_while_it_reboots() {
    for like in BOTH {
        let r = Kit::new(like, 1.0, 0.0, 3, 300.0).await;
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.until(30, "第一首", |s| s["playing"] == true && s["pos"].as_f64().unwrap() > 1.0).await;
        r.p.toggle().await.unwrap();
        assert!(r.fake.until(Duration::from_secs(5), |n| n.transport == Transport::Paused).await);
        sleep(Duration::from_secs(3)).await;
        r.fake.reboot(ms(3000), false);
        r.until(5, "斷線", |_| r.events().iter().any(|e| e.0 == "lost")).await;
        r.p.seek(0.0).await.unwrap();
        r.p.toggle().await.unwrap();
        let end = Instant::now() + Duration::from_secs(8);
        while Instant::now() < end {
            assert!(r.state()["playing"] == true, "{like:?} {} {:?}", r.state(), r.events());
            sleep(ms(2)).await;
        }
        assert!(r.shop.whose(&r.fake.now().uri) == Some(1) && r.fake.now().transport == Transport::Playing, "{like:?} {:?}", r.fake.now());
        r.p.stop().await;
    }
}
