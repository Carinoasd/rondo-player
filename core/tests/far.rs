//! 播到網路播放機（模擬的 LUMIN）。真機像哪一種不知道，所以兩種脾氣都跑，再加上狀態慢一秒的。
mod common;
#[path = "common/server.rs"]
mod server;
use lumin::fake::{wav, Asleep, Config, Fake, Files, Halt, Like, Other};
use lumin::Transport;
use rondo_core::player::far::{Later, Miss, Song, Source};
use rondo_core::player::{Host, Player, Sleep};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use server::{until, Rig};
use tokio::time::sleep;

const LONG: Duration = Duration::from_secs(60);
/// 電腦上的裝置，名稱照系統分。
const HOME: &str = if cfg!(target_os = "macos") { "coreaudio/{1}" } else { "wasapi/{1}" };

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// 給播放機拿檔的假來源：真的有檔案，只是沒有音樂庫。
struct Shop {
    /// 換位址時換到另一個
    files: [Files; 2],
    at: AtomicUsize,
    songs: Mutex<HashMap<i64, (f64, Vec<u8>)>>,
    broken: Mutex<HashMap<i64, String>>,
    mime: Mutex<HashMap<i64, String>>,
    slow: Mutex<Duration>,
    open: AtomicBool,
    awake: AtomicBool,
    asked: Mutex<Option<u64>>,
    /// 檔案換過（改了標籤），網址跟著不同，舊的拿不到
    changed: Mutex<HashSet<i64>>,
    /// 說拿得到，去拿卻沒有
    lost: Mutex<HashSet<i64>>,
}

impl Shop {
    fn new(n: i64, seconds: f64) -> Arc<Self> {
        let s = Self {
            files: [Files::start(Ipv4Addr::LOCALHOST).unwrap(), Files::start(Ipv4Addr::LOCALHOST).unwrap()], at: AtomicUsize::new(0), songs: Mutex::default(), broken: Mutex::default(), mime: Mutex::default(),
            slow: Mutex::default(), open: AtomicBool::new(false), awake: AtomicBool::new(false), asked: Mutex::new(None), changed: Mutex::default(), lost: Mutex::default(),
        };
        (1..=n).for_each(|i| s.put(i, seconds));
        Arc::new(s)
    }

    fn put(&self, id: i64, seconds: f64) {
        // 取樣率很低，一首才幾十 KB
        self.songs.lock().unwrap().insert(id, (seconds, wav(seconds, 100, 3.0 + (id % 40) as f64)));
    }

    /// 這幾首的資料夾斷了、接回來：播放機手上的網址也拿不到。
    fn folder(&self, ids: &[i64], there: bool) {
        for id in ids {
            if there {
                self.broken.lock().unwrap().remove(id);
                self.url(*id);
            } else {
                self.broken.lock().unwrap().insert(*id, "連不到這個資料夾".into());
                self.files[self.at.load(SeqCst)].remove(&format!("{id}.wav"));
            }
        }
    }

    fn change(&self, id: i64) {
        self.changed.lock().unwrap().insert(id);
        self.files[self.at.load(SeqCst)].remove(&format!("{id}.wav"));
    }

    fn url(&self, id: i64) -> String {
        let f = &self.files[self.at.load(SeqCst)];
        let bytes = self.songs.lock().unwrap()[&id].1.clone();
        // 前面多一個 0，還是同一首
        let zero = if self.changed.lock().unwrap().contains(&id) { "0" } else { "" };
        let name = format!("{zero}{id}.wav");
        // 每次問網址都會放一次檔案，拿掉的不能又放回去
        if self.lost.lock().unwrap().contains(&id) {
            return f.put("x", "", vec![]).trim_end_matches('x').to_string() + &name;
        }
        f.put(&name, "audio/wav", bytes)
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
        let u = self.files[self.at.load(SeqCst)].put("x", "", vec![]);
        self.open.load(SeqCst).then(|| u.trim_end_matches("/x").to_string())
    }
    fn song(&self, id: i64) -> Later<'_, Result<Song, Miss>> {
        Box::pin(async move {
            let slow = *self.slow.lock().unwrap();
            if !slow.is_zero() {
                sleep(slow).await;
            }
            if let Some(e) = self.broken.lock().unwrap().get(&id) {
                return Err(if e.starts_with("連不到") || e.starts_with("硬碟") { Miss::Gone(e.clone()) } else { Miss::Bad(e.clone()) });
            }
            let Some(seconds) = self.songs.lock().unwrap().get(&id).map(|s| s.0) else { return Err(Miss::Bad("找不到這首歌".into())) };
            let mime = self.mime.lock().unwrap().get(&id).cloned().unwrap_or("audio/wav".into());
            let track = lumin::Track { url: self.url(id), mime, title: format!("曲{id}"), seconds: Some(seconds), ..Default::default() };
            Ok(Song { track, sent: json!({"converted": false}) })
        })
    }
    fn asked(&self) -> Option<u64> {
        *self.asked.lock().unwrap()
    }
    fn whose(&self, url: &str) -> Option<i64> {
        url.rsplit('/').next()?.strip_suffix(".wav")?.parse().ok()
    }
    fn awake(&self, on: bool) {
        self.awake.store(on, SeqCst);
    }
}

struct Home {
    shop: Arc<Shop>,
    played: Mutex<Vec<i64>>,
    told: AtomicUsize,
}

impl Host for Home {
    fn lookup(&self, _: i64) -> Result<(String, String), String> {
        Err("這裡不會用到".into())
    }
    fn changed(&self, _: bool) {
        self.told.fetch_add(1, SeqCst);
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

#[derive(Clone, Copy, Debug)]
struct Kind {
    like: Like,
    lag: Duration,
    speed: f64,
}

/// 兩種脾氣，再加上狀態慢一秒的（時間走慢一點，一秒才不會是半首歌）。
fn kinds() -> Vec<Kind> {
    let like = |lag, speed| Like::ALL.map(|like| Kind { like, lag, speed });
    [like(ms(0), 50.0), like(ms(1000), 6.0)].concat()
}

/// 每一種同時跑，任何一種失敗就失敗。
async fn each<F: std::future::Future<Output = ()> + Send + 'static>(all: Vec<Kind>, f: impl Fn(Kind) -> F) {
    let jobs: Vec<_> = all.into_iter().map(|k| tokio::spawn(f(k))).collect();
    for j in jobs {
        j.await.unwrap();
    }
}

struct Kit {
    p: Arc<Player>,
    fake: Fake,
    shop: Arc<Shop>,
    home: Arc<Home>,
    kind: Kind,
}

fn device(f: &Fake) -> String {
    format!("lumin/{}", f.udn())
}

/// 測試用的時間：跟著播放機的倍率。
fn pace(p: &Player, f: &Fake, k: Kind) {
    p.far.pace(|x| {
        (x.rate, x.remote, x.search) = (k.speed, f.remote(), f.search());
        (x.tick, x.lag, x.grace, x.wait) = if k.lag.is_zero() { (ms(30), ms(80), ms(600), ms(600)) } else { (ms(100), k.lag + ms(300), ms(2500), ms(1500)) };
        x.back = [ms(20), ms(50), ms(100), ms(200), ms(300), ms(300)];
    });
}

impl Kit {
    /// 有 `n` 首各 `seconds` 秒的歌，已經選了播放機並連上。
    async fn new(k: Kind, n: i64, seconds: f64) -> Self {
        Self::with(k, n, seconds, |_| {}).await
    }

    async fn with(k: Kind, n: i64, seconds: f64, f: impl FnOnce(&mut Config)) -> Self {
        let mut c = Config { like: k.like, lag: k.lag, speed: k.speed, keep: false, ..Config::default() };
        f(&mut c);
        let fake = Fake::start(c).unwrap();
        let shop = Shop::new(n, seconds);
        let home = Arc::new(Home { shop: shop.clone(), played: Mutex::default(), told: AtomicUsize::new(0) });
        let p = Player::new("沒有這個程式".into(), home.clone(), None, true);
        pace(&p, &fake, k);
        p.far.add(&fake.url()).await.unwrap();
        p.set_output(Some(device(&fake)), None, false).await.unwrap();
        let k = Self { p, fake, shop, home, kind: k };
        k.until("連上", |s| s["far"]["link"] == "on").await;
        k
    }

    fn state(&self) -> Value {
        self.p.state()
    }

    fn played(&self) -> Vec<i64> {
        self.home.played.lock().unwrap().clone()
    }

    async fn until(&self, what: &str, f: impl Fn(&Value) -> bool) {
        let end = Instant::now() + LONG;
        while !f(&self.state()) {
            assert!(Instant::now() < end, "{:?} 等不到「{what}」：{}，已播 {:?}，播放機 {:?}，{:#?}", self.kind, self.state(), self.played(), self.fake.now(), self.events());
            sleep(ms(5)).await;
        }
    }

    /// 播放機清單裡是哪幾首。
    fn list(&self) -> Vec<i64> {
        self.fake.uris().iter().map(|u| self.shop.whose(u).unwrap_or(0)).collect()
    }

    async fn listed(&self, want: &[i64]) {
        let end = Instant::now() + LONG;
        while self.list() != want {
            assert!(Instant::now() < end, "{:?} 清單 {:?}，要 {want:?}：{}", self.kind, self.list(), self.state());
            sleep(ms(5)).await;
        }
    }

    /// 播放機真的在播第 `id` 首。
    async fn sounding(&self, id: i64) {
        let ok = self.fake.until(LONG, |n| n.transport == Transport::Playing && self.shop.whose(&n.uri) == Some(id)).await;
        assert!(ok, "{:?} 沒有在播 {id}：{:?}，{}，{:?}", self.kind, self.fake.now(), self.state(), self.events());
    }

    /// 狀態早就跟上了之後還是這樣。
    async fn calm(&self) {
        sleep(self.kind.lag * 2 + ms(700)).await;
    }

    fn events(&self) -> Vec<(&'static str, i64)> {
        self.p.far.log().iter().map(|e| (e.kind, e.nth)).collect()
    }

    fn happened(&self, kind: &str) -> usize {
        self.p.far.log().iter().filter(|e| e.kind == kind).count()
    }

    /// 音量從頭到尾沒有動過
    async fn done(self) {
        assert_eq!((self.fake.count("SetVolume"), self.fake.count("SetMute"), self.fake.count("VolumeInc")), (0, 0, 0));
        self.p.stop().await;
    }
}

fn on(i: i64) -> impl Fn(&Value) -> bool {
    move |s| s["index"] == i && s["playing"] == true && s["pos"].as_f64().unwrap() > 0.0
}

// ---------- 連上與連續播 ----------

/// 第一次連上只問不動；按了播放才接手，照順序播完，每首算一次。
#[tokio::test]
async fn plays_through_and_counts() {
    each(kinds(), |k| async move {
        let r = Kit::with(k, 3, 20.0, |_| {}).await;
        r.fake.others(Other::Add { uri: "http://127.0.0.1:1/別人的".into(), didl: String::new() });
        r.calm().await;
        let ask = ["Standby", "TracksMax", "ProtocolInfo", "Characteristics", "Volume", "Mute", "Id", "TransportState", "Time", "IdArray", "Read", "Details", "SourceIndex", "SourceXml", "Repeat", "Shuffle"];
        assert!(r.fake.calls().iter().all(|c| ask.contains(&&*c.action)), "{:?}", r.fake.calls());
        assert_eq!((r.fake.now().ids.len(), r.state()["volume"].as_f64()), (1, Some(50.0)));
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.until("第一首", on(0)).await;
        let s = r.state();
        assert_eq!((&s["far"]["mine"], &s["far"]["link"], &s["out"], &s["dur"]), (&json!(true), &json!("on"), &json!({}), &json!(20.0)));
        assert!(r.shop.awake.load(SeqCst));
        r.until("第三首", on(2)).await;
        r.until("播完", |s| s["idle"] == true).await;
        assert_eq!((r.played(), r.state()["index"].as_i64(), r.state()["playing"].as_bool()), (vec![1, 2, 3], Some(2), Some(false)), "{k:?}");
        assert!(r.fake.played().iter().all(|p| p.ended), "{k:?} {:?}", r.fake.played());
        // 播完再按播放：從最後那首重新開始，和在電腦播一樣
        r.p.toggle().await.unwrap();
        r.sounding(3).await;
        assert_eq!(r.happened("kick") + r.happened("failed") + r.happened("moved"), 0, "{k:?} {:?}", r.events());
        r.done().await;
    }).await;
}

/// 清單一直補，不超過播放機說的上限；重複全部與單曲循環由 Rondo 決定放什麼。
#[tokio::test]
async fn keeps_the_list_filled() {
    each(kinds(), |k| async move {
        let r = Kit::with(k, 30, 200.0, |c| c.tracks_max = 12).await;
        r.p.play((1..=30).collect(), 5, false).await.unwrap();
        r.listed(&(6..=16).collect::<Vec<_>>()).await;
        r.p.next().await.unwrap();
        r.listed(&(7..=17).collect::<Vec<_>>()).await;
        r.p.goto(28).await.unwrap();
        r.listed(&[29, 30]).await;
        r.p.set_repeat("all").await.unwrap();
        r.listed(&[29, 30, 1, 2, 3, 4, 5, 6, 7, 8, 9]).await;
        r.p.set_repeat("one").await.unwrap();
        r.listed(&[29; 11]).await;
        r.p.set_repeat("off").await.unwrap();
        r.p.set_sleep(Some(Sleep::Track)).await.unwrap();
        r.listed(&[29]).await;
        r.p.set_sleep(None).await.unwrap();
        r.listed(&[29, 30]).await;
        // 播完這張：假的專輯是編號除以十
        r.p.goto(15).await.unwrap();
        r.p.set_sleep(Some(Sleep::Album)).await.unwrap();
        r.listed(&[16, 17, 18, 19]).await;
        r.sounding(16).await;
        assert!(!r.fake.now().repeat && !r.fake.now().shuffle);
        assert_eq!(r.played(), [] as [i64; 0]);
        r.done().await;
    }).await;
}

/// 改佇列只動不同的那幾首，正在播的不中斷。
#[tokio::test]
async fn edits_touch_only_what_changed() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 160, 600.0).await;
        r.p.play((1..=150).collect(), 0, false).await.unwrap();
        r.listed(&(1..=150).collect::<Vec<_>>()).await;
        r.sounding(1).await;
        let touched = |r: &Kit| { let n = (r.fake.count("Insert"), r.fake.count("DeleteId")); r.fake.forget(); n };
        r.fake.forget();
        // 移動一首
        r.p.shift_to(100, 101, 1).await.unwrap();
        let mut want: Vec<i64> = [1, 101].into_iter().chain((2..=150).filter(|i| *i != 101)).collect();
        r.listed(&want).await;
        assert_eq!(touched(&r), (1, 1), "{k:?}");
        // 加到下一首、移除、復原
        let shot = r.p.shot();
        r.p.add(vec![151, 152], true).await.unwrap();
        r.p.remove(10).await.unwrap();
        want.splice(1..1, [151, 152]);
        want.remove(10);
        r.listed(&want).await;
        assert_eq!(touched(&r), (2, 1), "{k:?}");
        r.p.back(&shot, true).await.unwrap();
        want = shot.ids.clone();
        r.listed(&want).await;
        assert_eq!(touched(&r), (1, 2), "{k:?}");
        // 掃描後少了幾首
        r.p.prune(|i| i % 50 != 3).await.unwrap();
        want.retain(|i| i % 50 != 3);
        r.listed(&want).await;
        assert_eq!(touched(&r), (0, 3), "{k:?}");
        r.p.shuffle_rest().await.unwrap();
        let now = r.p.queue().0;
        r.listed(&now).await;
        assert_eq!((r.fake.played(), r.state()["index"].as_i64()), (vec![], Some(0)), "{k:?} 正在播的不能斷");
        // 拿掉正在播的：換下一首
        r.p.remove(0).await.unwrap();
        r.sounding(now[1]).await;
        r.listed(&now[1..]).await;
        r.p.clear().await.unwrap();
        r.listed(&[]).await;
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Stopped).await);
        assert_eq!((r.state()["playing"].as_bool(), r.state()["idle"].as_bool()), (Some(false), Some(true)));
        r.done().await;
    }).await;
}

/// 暫停、繼續、拉進度、上一首下一首。
#[tokio::test]
async fn buttons_do_what_they_say() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 2.0, ..k }, 4, 100.0).await;
        r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
        r.until("第一首", on(0)).await;
        r.p.toggle().await.unwrap();
        assert_eq!(r.state()["playing"], false, "馬上就要顯示");
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Paused).await);
        r.calm().await;
        assert_eq!(r.state()["playing"], false);
        // 暫停時拉進度，還是暫停；繼續才從那裡播
        r.p.seek(50.0).await.unwrap();
        r.calm().await;
        assert_eq!((r.state()["pos"].as_f64(), r.fake.now().transport), (Some(50.0), Transport::Paused), "{k:?}");
        r.p.toggle().await.unwrap();
        let ok = r.fake.until(LONG, |n| n.transport == Transport::Playing && n.seconds >= 50.0 && n.seconds < 62.0).await;
        assert!(ok, "{k:?} {:?}", r.fake.now());
        r.calm().await;
        let at = r.state()["pos"].as_f64().unwrap();
        assert!((50.0..75.0).contains(&at) && r.state()["playing"] == true, "{k:?} {at}");
        // 播著的時候拉
        r.p.seek(20.0).await.unwrap();
        assert!(r.fake.until(LONG, |n| (20.0..30.0).contains(&n.seconds)).await);
        r.calm().await;
        assert!((20.0..45.0).contains(&r.state()["pos"].as_f64().unwrap()), "{k:?} {}", r.state());
        assert_eq!(r.played(), [1]);
        r.p.next().await.unwrap();
        assert_eq!((r.state()["index"].as_i64(), r.state()["playing"].as_bool()), (Some(1), Some(true)));
        r.sounding(2).await;
        // 連按
        for _ in 0..2 {
            r.p.next().await.unwrap();
        }
        r.sounding(4).await;
        r.until("第四首", on(3)).await;
        r.p.prev().await.unwrap();
        r.sounding(3).await;
        r.listed(&[3, 4]).await;
        r.calm().await;
        assert_eq!((r.state()["index"].as_i64(), r.state()["playing"].as_bool(), r.happened("moved")), (Some(2), Some(true), 0), "{k:?} {:?}", r.events());
        // 從手機移過來，那邊是暫停的：不出聲，按播放才從那裡開始
        r.p.take_over(vec![2, 1], 1, 30.0, true, "all", true).await.unwrap();
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Stopped).await);
        r.calm().await;
        assert_eq!((r.state()["playing"].as_bool(), r.state()["pos"].as_f64(), r.p.counted()), (Some(false), Some(30.0), true));
        r.p.toggle().await.unwrap();
        r.sounding(1).await;
        assert!(r.fake.until(LONG, |n| n.seconds >= 30.0).await);
        r.until("接著", |s| s["pos"].as_f64().unwrap() >= 30.0 && s["playing"] == true).await;
        // 一次連播三首的指令，播放機最後只聽最後一個
        r.p.stop().await;
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Stopped).await, "關掉就沒有聲音");
    }).await;
}

// ---------- 播完一首就停 ----------

/// 有的播放機播完一首就停，停下來的樣子有五種。每一種都要自己接下去，順序與次數不變。
#[tokio::test]
async fn a_player_that_stops_after_each_song_is_nudged() {
    for how in [Halt::End, Halt::Start, Halt::Next, Halt::First, Halt::Blank] {
        each(kinds(), move |k| async move {
            let r = Kit::new(k, 4, 20.0).await;
            r.fake.faults(|f| f.halt = Some(how));
            r.p.play(vec![4, 1, 3], 0, false).await.unwrap();
            r.until("播完", |s| s["idle"] == true).await;
            assert_eq!((r.played(), r.state()["index"].as_i64()), (vec![4, 1, 3], Some(2)), "{k:?} {how:?} {:?}", r.events());
            assert_eq!((r.happened("kick"), r.happened("failed")), (2, 0), "{k:?} {how:?} {:?}", r.events());
            assert!(r.fake.played().iter().map(|p| r.shop.whose(&p.uri).unwrap()).eq([4, 1, 3]), "{k:?} {how:?}");
            r.done().await;
        }).await;
    }
}

/// 別人按停在中間的，不自己又播起來；在 LUMIN 的 App 按暫停、繼續、換歌都跟上，換掉的不算播完。
#[tokio::test]
async fn others_pressing_buttons_are_followed() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: k.speed.min(10.0), ..k }, 6, 100.0).await;
        r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
        r.listed(&[1, 2, 3, 4]).await;
        r.until("第一首", on(0)).await;
        r.fake.others(Other::Pause);
        r.until("暫停", |s| s["playing"] == false).await;
        r.fake.others(Other::Resume);
        r.until("繼續", |s| s["playing"] == true).await;
        // 按了下一首
        let id = r.fake.now().ids[1];
        r.fake.others(Other::Play(id));
        r.until("第二首", on(1)).await;
        assert_eq!(r.played(), [] as [i64; 0], "{k:?} 沒有播完不能算");
        r.fake.others(Other::Stop);
        r.until("停了", |s| s["playing"] == false && s["far"]["why"] == "stopped").await;
        r.calm().await;
        assert_eq!((r.fake.now().transport, r.state()["index"].as_i64(), r.state()["playing"].as_bool()), (Transport::Stopped, Some(1), Some(false)), "{k:?} 不能自己又播起來");
        // 這邊按播放，從停下的地方
        let at = r.state()["pos"].as_f64().unwrap();
        r.p.toggle().await.unwrap();
        r.sounding(2).await;
        assert!(r.fake.until(LONG, |n| n.seconds >= at.floor()).await);
        r.until("接著", on(1)).await;
        // 停著的時候在 App 按播放
        r.fake.others(Other::Stop);
        r.until("停了", |s| s["playing"] == false).await;
        r.calm().await;
        let id = r.fake.now().ids[1];
        r.fake.others(Other::Play(id));
        r.until("第三首", on(2)).await;
        // 音量在別處調的，畫面跟上
        r.fake.others(Other::Volume(33));
        r.until("音量", |s| s["volume"] == 33.0).await;
        assert!(r.happened("moved") == 1 && r.happened("kick") == 0, "{:?}", r.events());
        r.done().await;
    }).await;
}

/// 停下來時說的話：五首都是自己拿不出來的（版權鎖、檔案不見了）就說那個理由；只要夾著播放機來不了的，就是防火牆的問題。
#[tokio::test]
async fn why_it_gave_up() {
    const LOCKED: &str = "有版權保護，不能播放";
    const WALL: &str = "播放機連不到這台電腦拿檔案，可能被防火牆擋住";
    let k = kinds()[0];
    for (bad, want) in [(&[1, 2, 3, 4, 5, 6, 7, 8, 9][..], LOCKED), (&[1, 2, 3, 4, 5], WALL), (&[5], WALL), (&[4, 5], WALL), (&[2, 5], WALL), (&[1], WALL), (&[1, 2, 3, 4], WALL)] {
        let r = Kit::new(k, 9, 20.0).await;
        *r.shop.asked.lock().unwrap() = Some(0);
        for i in 1..=9 {
            r.shop.songs.lock().unwrap().get_mut(&i).unwrap().1.clear();
        }
        r.shop.broken.lock().unwrap().extend(bad.iter().map(|b| (*b, LOCKED.to_string())));
        r.p.play((1..=9).collect(), 0, false).await.unwrap();
        // 解不開的不算在連續五首裡，也可能是整個佇列都走完了
        r.until("停下", |s| s["far"]["why"] == "failed" || s["idle"] == true && s["index"] == 8).await;
        r.calm().await;
        assert_eq!(r.state()["error"], want, "第 {bad:?} 首有鎖：{:?}", r.events());
        r.done().await;
    }
}

/// 整張有版權鎖的專輯夾在中間：再多首都跳過，後面好的照播。
#[tokio::test]
async fn a_locked_album_does_not_end_the_queue() {
    let r = Kit::new(Kind { speed: 20.0, ..kinds()[0] }, 9, 20.0).await;
    r.shop.broken.lock().unwrap().extend((2..=8).map(|i| (i, "有版權保護，不能播放".to_string())));
    r.p.play((1..=9).collect(), 0, false).await.unwrap();
    r.until("播到最後一首", |s| s["index"] == 8 && s["playing"] == true && s["pos"].as_f64() > Some(1.0)).await;
    assert_eq!(r.happened("gaveup"), 0, "{:?}", r.events());
    r.done().await;
}

/// 全部都拿不到：連續五首就停，說清楚，不會沒完沒了。
#[tokio::test]
async fn giving_up_after_five() {
    each(kinds(), |k| async move {
        let r = Kit::new(k, 9, 20.0).await;
        *r.shop.asked.lock().unwrap() = Some(0);
        for i in 1..=9 {
            r.shop.songs.lock().unwrap().get_mut(&i).unwrap().1.clear();
        }
        r.p.play((1..=9).collect(), 0, false).await.unwrap();
        r.until("停下", |s| s["far"]["why"] == "failed").await;
        r.calm().await;
        let s = r.state();
        assert_eq!((&s["playing"], &s["error"]), (&json!(false), &json!("播放機連不到這台電腦拿檔案，可能被防火牆擋住")), "{k:?} {:?}", r.events());
        assert_eq!((r.happened("gaveup"), r.played()), (1, vec![]), "{k:?} {:?}", r.events());
        r.fake.forget();
        r.calm().await;
        assert_eq!(r.fake.count("SeekId"), 0, "停下之後不再試");
        r.done().await;
    }).await;
}

/// 有一首播不了：跳過去，說是哪一種問題，其他照播。
#[tokio::test]
async fn one_bad_song_is_skipped() {
    each(kinds(), |k| async move {
        let slow = Kind { speed: k.speed.min(20.0), ..k };
        for (how, say) in [("不收", "播放機不收這種格式"), ("沒有檔案", "找不到這個檔案"), ("壞的", "播放機播不了這首歌")] {
            for first in [false, true] {
                let r = Kit::new(slow, 4, 30.0).await;
                r.fake.faults(|f| f.reject = vec!["audio/x-odd".into()]);
                match how {
                    "不收" => drop(r.shop.mime.lock().unwrap().insert(2, "audio/x-odd".into())),
                    "沒有檔案" => drop(r.shop.broken.lock().unwrap().insert(2, "找不到這個檔案".into())),
                    _ => r.shop.songs.lock().unwrap().get_mut(&2).unwrap().1.clear(),
                }
                let ids = if first { vec![2, 1, 3] } else { vec![1, 2, 3] };
                r.p.play(ids, 0, false).await.unwrap();
                r.until("說了", |s| s["error"] == say).await;
                r.until("最後一首", on(2)).await;
                r.until("播完", |s| s["idle"] == true).await;
                assert_eq!((r.played(), r.state()["error"].clone()), (vec![1, 3], Value::Null), "{k:?} {how} {first} {:?}", r.events());
                // 播放機自己跳過的、停住的都要記下是哪一首
                let at = i64::from(!first);
                assert!(r.events().contains(&("failed", at)) && r.happened("failed") == 1, "{k:?} {how} {first} {:?}", r.events());
                r.done().await;
            }
        }
    }).await;
}

// ---------- 斷線 ----------

impl Kit {
    fn heard(&self) -> Vec<i64> {
        self.fake.played().iter().filter(|p| p.ended).map(|p| self.shop.whose(&p.uri).unwrap_or(0)).collect()
    }
}

/// 短斷、長斷期間播過好幾首、換了埠：接回後跟上，次數補算，不重複。
#[tokio::test]
async fn reconnects_and_counts_what_was_missed() {
    each(kinds(), |k| async move {
        let r = Kit::new(k, 9, 24.0).await;
        r.p.play((1..=9).collect(), 0, false).await.unwrap();
        r.listed(&(1..=9).collect::<Vec<_>>()).await;
        r.until("第一首", on(0)).await;
        // 斷到第五首中間才回來
        r.fake.refuse(Duration::from_secs_f64((4.0 * 24.0 + 6.0) / k.speed));
        // 斷線時按什麼都馬上回來
        r.until("斷線", |s| s["playing"] == true && !s["far"].is_null()).await;
        let t = Instant::now();
        r.p.seek(3.0).await.unwrap();
        r.p.set_volume(90.0).await.unwrap();
        assert!(t.elapsed() < ms(200), "{:?}", t.elapsed());
        r.until("接回", |_| r.happened("back") == 1).await;
        r.until("第六首以後", |s| s["index"].as_i64() >= Some(5)).await;
        r.until("播完", |s| s["idle"] == true).await;
        assert_eq!((r.played(), r.heard()), ((1..=9).collect(), (1..=9).collect()), "{k:?} {:?}", r.events());
        assert!(r.fake.played().iter().all(|p| p.ended), "{k:?} 音樂沒有斷 {:?}", r.fake.played());
        assert_eq!((r.happened("failed"), r.happened("moved"), r.happened("lost")), (0, 0, 1), "{k:?} {:?}", r.events());
        r.done().await;
    }).await;
}

/// 整台重開、換了埠：清單沒了，從停下的地方接著播，不重算。暫停著的不出聲。
#[tokio::test]
async fn a_reboot_picks_up_where_it_was() {
    for how in ["在播", "暫停"] {
        each(kinds(), move |k| async move {
            let r = Kit::new(Kind { speed: k.speed.min(10.0), ..k }, 4, 100.0).await;
            r.p.play(vec![1, 2, 3], 1, false).await.unwrap();
            r.p.seek(60.0).await.unwrap();
            r.until("過半", |s| s["pos"].as_f64().unwrap() > 60.0).await;
            r.until("算過一次", |_| r.played() == [2]).await;
            if how == "暫停" {
                r.p.toggle().await.unwrap();
                assert!(r.fake.until(LONG, |n| n.transport == Transport::Paused).await);
                r.calm().await;
            }
            let at = r.state()["pos"].as_f64().unwrap();
            r.fake.reboot(ms(500) + k.lag, true);
            r.until("接回", |_| r.happened("reboot") == 1).await;
            if how == "暫停" {
                r.calm().await;
                assert_eq!((r.fake.now().transport, r.state()["playing"].as_bool()), (Transport::Stopped, Some(false)), "{k:?}");
                assert!((r.state()["pos"].as_f64().unwrap() - at).abs() < 2.0, "{k:?} {} {at}", r.state());
                r.p.toggle().await.unwrap();
            }
            r.sounding(2).await;
            assert!(r.fake.until(LONG, |n| n.seconds >= at.floor()).await);
            r.until("跟上", |s| s["index"] == 1 && s["pos"].as_f64().unwrap() >= at.floor()).await;
            r.listed(&[2, 3]).await;
            r.until("第三首", on(2)).await;
            assert_eq!(r.played(), [2], "{k:?} 不重複算 {:?}", r.events());
            r.done().await;
        }).await;
    }
}

/// 斷太久才回來，歌已經停了：停在原地等使用者。
#[tokio::test]
async fn back_too_late_stays_quiet() {
    for reboot in [true, false] {
        each(kinds(), move |k| async move {
            let shop = Shop::new(3, 40.0);
            let home = Arc::new(Home { shop: shop.clone(), played: Mutex::default(), told: AtomicUsize::new(0) });
            let fake = Fake::start(Config { like: k.like, lag: k.lag, speed: k.speed, ..Config::default() }).unwrap();
            let p = Player::new("沒有這個程式".into(), home.clone(), None, true);
            pace(&p, &fake, k);
            p.far.pace(|x| x.late = ms(300));
            p.far.add(&fake.url()).await.unwrap();
            p.set_output(Some(device(&fake)), None, false).await.unwrap();
            let r = Kit { p, fake, shop, home, kind: k };
            r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
            r.until("第一首", on(0)).await;
            r.fake.faults(|f| f.halt = Some(Halt::Blank));
            let down = Duration::from_secs_f64(45.0 / k.speed) + ms(400);
            if reboot { r.fake.reboot(down, false) } else { r.fake.refuse(down) }
            r.until("接回", |s| s["far"]["why"] == "reboot").await;
            r.calm().await;
            assert_eq!((r.fake.now().transport, r.state()["playing"].as_bool()), (Transport::Stopped, Some(false)), "{k:?}");
            // 沒有重開的，第一首其實播完了
            assert_eq!((r.played(), r.state()["index"].as_i64()), if reboot { (vec![], Some(0)) } else { (vec![1], Some(1)) }, "{k:?} {reboot} {:?}", r.events());
            r.fake.faults(|f| f.halt = None);
            r.p.toggle().await.unwrap();
            r.sounding(if reboot { 1 } else { 2 }).await;
            r.done().await;
        }).await;
    }
}

/// 連不到的時候按：馬上顯示，接回來才送；一直連不到的播放過一陣子就算了，不會後來突然出聲。
#[tokio::test]
async fn pressing_while_unreachable() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: k.speed.min(5.0), ..k }, 4, 200.0).await;
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.until("第一首", on(0)).await;
        r.fake.refuse(ms(900));
        let t = Instant::now();
        r.p.toggle().await.unwrap();
        assert!(t.elapsed() < ms(100) && r.state()["playing"] == false);
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Paused).await, "接回來要補上");
        r.calm().await;
        assert_eq!(r.state()["playing"], false, "{k:?} {:?}", r.events());
        r.fake.refuse(ms(900));
        r.p.next().await.unwrap();
        assert_eq!((r.state()["index"].as_i64(), r.state()["playing"].as_bool()), (Some(1), Some(true)));
        r.sounding(2).await;
        r.calm().await;
        assert!(on(1)(&r.state()), "{k:?} {}", r.state());
        // 還連不到就結束程式：不會等很久
        r.fake.refuse(Duration::from_secs(30));
        let t = Instant::now();
        r.p.stop().await;
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    }).await;
}

// ---------- 別人插隊 ----------

fn theirs(r: &Kit, n: i64) -> Other {
    let t = lumin::Track { url: r.shop.files[1].put(&format!("x{n}.wav"), "audio/wav", wav(20.0, 100, 3.0)), mime: "audio/wav".into(), title: format!("別人的 {n}"), seconds: Some(20.0), ..Default::default() };
    Other::Add { uri: t.url.clone(), didl: t.didl() }
}

/// 別的 App 換掉清單：讓給他，不搶；按播放才拿回來，從停下的地方。
#[tokio::test]
async fn a_replaced_list_is_left_alone() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: k.speed.min(5.0), ..k }, 4, 100.0).await;
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.listed(&[1, 2, 3]).await;
        r.until("第一首", on(0)).await;
        r.fake.others(Other::Clear);
        (1..=2).for_each(|n| r.fake.others(theirs(&r, n)));
        r.fake.others(Other::Play(r.fake.now().ids[0]));
        r.until("讓出", |s| s["far"]["why"] == "taken" && s["playing"] == false).await;
        r.fake.forget();
        r.calm().await;
        let ask = ["Id", "TransportState", "Time", "Volume", "Mute", "Read", "IdArray", "ReadList", "Details"];
        assert!(r.fake.calls().iter().all(|c| ask.contains(&&*c.action)), "{k:?} {:?}", r.fake.calls());
        assert_eq!((r.fake.now().title.as_str(), r.p.queue().0, r.played()), ("別人的 1", vec![1, 2, 3], vec![]));
        assert!(!r.shop.awake.load(SeqCst));
        // 睡眠定時到了，別人正在用：不能叫它待機
        r.p.set_sleep(Some(Sleep::At(Instant::now()))).await.unwrap();
        r.p.doze().await;
        r.calm().await;
        assert!(!r.fake.now().standby && r.fake.now().transport == Transport::Playing, "{k:?}");
        r.p.set_playing(true).await.unwrap();
        r.sounding(1).await;
        r.listed(&[1, 2, 3]).await;
        r.until("拿回來", on(0)).await;
        r.done().await;
    }).await;
}

/// 插一首、刪一首、換到別的來源再回來。
#[tokio::test]
async fn small_changes_by_others_are_followed() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: k.speed.min(10.0), ..k }, 6, 60.0).await;
        r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
        r.listed(&[1, 2, 3, 4]).await;
        r.until("第一首", on(0)).await;
        r.calm().await;
        // 刪掉第三首：佇列跟著少，不會又放回去
        r.fake.others(Other::Delete(r.fake.now().ids[2]));
        r.until("跟上", |s| s["count"] == 3).await;
        r.calm().await;
        assert_eq!((r.p.queue().0, r.list()), (vec![1, 2, 4], vec![1, 2, 4]), "{k:?}");
        // 加了一首別的在最後，播完我們的就播它，畫面說得出來
        r.fake.others(theirs(&r, 7));
        r.until("認出來", |_| r.happened("added") == 1).await;
        r.p.goto(2).await.unwrap();
        r.until("第三首", on(2)).await;
        r.until("別人的", |s| s["far"]["guest"]["title"] == "別人的 7").await;
        assert_eq!((r.state()["index"].as_i64(), r.played().last()), (Some(2), Some(&4)), "{k:?}");
        r.until("播完", |s| s["idle"] == true).await;
        assert_eq!(r.played().iter().filter(|i| **i == 4).count(), 1, "{k:?}");
        // 換到別的來源：讓出
        r.p.play(vec![5, 6], 0, false).await.unwrap();
        r.until("第一首", on(0)).await;
        r.calm().await;
        r.fake.others(Other::Source(1));
        r.until("讓出", |s| s["far"]["why"] == "source" && s["playing"] == false).await;
        r.fake.forget();
        r.calm().await;
        assert!(r.fake.count("Play") + r.fake.count("SeekId") + r.fake.count("SetSourceIndex") == 0 && r.fake.now().source == 1);
        r.p.toggle().await.unwrap();
        r.sounding(5).await;
        r.until("接著", on(0)).await;
        assert_eq!(r.fake.now().source, 0);
        // 換走又換回來，而且接著播我們的：跟上（像 upmpdcli 那樣整份重新編號）
        r.calm().await;
        if k.like == Like::Upmpdcli {
            r.fake.others(Other::Source(1));
            r.until("讓出", |s| s["far"]["why"] == "source").await;
            r.fake.others(Other::Source(0));
            r.until("跟上", |s| s["playing"] == true && s["far"]["mine"] == true).await;
            r.until("下一首", on(1)).await;
        }
        r.done().await;
    }).await;
}

// ---------- 逾時、待機 ----------

/// `Insert` 沒有回答，其實放進去了：不能放兩份。
#[tokio::test]
async fn a_lost_answer_does_not_add_twice() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 40, 300.0).await;
        r.shop.slow.lock().unwrap().clone_from(&ms(15));
        r.p.play((1..=40).collect(), 0, false).await.unwrap();
        for _ in 0..4 {
            sleep(ms(250)).await;
            r.fake.faults(|f| f.lost = 1);
        }
        r.listed(&(1..=40).collect::<Vec<_>>()).await;
        r.calm().await;
        assert_eq!((r.list(), r.p.queue().0.len()), ((1..=40).collect(), 40), "{k:?} {:?}", r.events());
        assert!(on(0)(&r.state()), "{k:?} {} {:?}", r.state(), r.events());
        r.done().await;
    }).await;
}

/// 待機中按播放會先叫醒，連只聽 UDP 指令的也是；睡眠定時到了叫它待機，可以關掉。
#[tokio::test]
async fn standby() {
    each(kinds(), |k| async move {
        for deaf in [false, true] {
            let r = Kit::with(k, 3, 100.0, |c| (c.standby, c.speed) = (true, 2.0)).await;
            r.fake.faults(|f| (f.asleep, f.deaf) = (Asleep::Silent, deaf));
            r.calm().await;
            assert!(r.fake.now().standby, "選了它不叫醒");
            r.p.play(vec![1, 2], 0, false).await.unwrap();
            r.sounding(1).await;
            assert!(!r.fake.now().standby);
            r.until("第一首", on(0)).await;
            r.calm().await;
            r.p.far.set_rest(false);
            r.p.set_sleep(Some(Sleep::At(Instant::now()))).await.unwrap();
            r.p.doze().await;
            assert!(r.fake.until(LONG, |n| n.transport == Transport::Paused).await);
            r.calm().await;
            assert!(!r.fake.now().standby && r.state()["sleep"].is_null());
            r.p.far.set_rest(true);
            r.p.toggle().await.unwrap();
            r.until("繼續", on(0)).await;
            r.calm().await;
            let at = r.state()["pos"].as_f64().unwrap();
            r.p.set_sleep(Some(Sleep::At(Instant::now()))).await.unwrap();
            r.p.doze().await;
            assert_eq!(r.state()["playing"], false);
            assert!(r.fake.until(LONG, |n| n.standby).await, "{k:?} {:?}", r.fake.calls());
            r.calm().await;
            assert_eq!((r.state()["far"]["why"].as_str(), r.state()["index"].as_i64()), (Some("standby"), Some(0)));
            // 隔天按播放：叫醒，從停下的地方
            r.p.toggle().await.unwrap();
            assert!(r.fake.until(LONG, |n| n.transport == Transport::Playing && n.seconds >= at).await, "{k:?} {:?}", r.fake.now());
            // 播完這首就停：也待機
            r.p.set_sleep(Some(Sleep::Track)).await.unwrap();
            r.p.seek(95.0).await.unwrap();
            assert!(r.fake.until(LONG, |n| n.standby).await, "{k:?}");
            r.until("播完", |s| s["idle"] == true && s["sleep"].is_null()).await;
            assert_eq!(r.played(), [1], "{k:?} {:?}", r.events());
            r.done().await;
        }
    }).await;
}

/// 電腦換了位址：清單裡的網址全部換掉，正在播的不斷。
#[tokio::test]
async fn a_new_address_renews_the_list() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: k.speed.min(10.0), ..k }, 8, 60.0).await;
        r.p.play((1..=8).collect(), 0, false).await.unwrap();
        r.listed(&(1..=8).collect::<Vec<_>>()).await;
        r.until("第一首", on(0)).await;
        let old = r.shop.base().unwrap();
        r.shop.at.store(1, SeqCst);
        let end = Instant::now() + LONG;
        while r.fake.uris()[1..].iter().any(|u| u.starts_with(&old)) || r.list() != (1..=8).collect::<Vec<_>>() {
            assert!(Instant::now() < end, "{k:?} {:?}", r.fake.uris());
            sleep(ms(5)).await;
        }
        assert!(r.fake.played().is_empty());
        r.until("第二首", on(1)).await;
        assert_eq!((r.played(), r.happened("base")), (vec![1], 1));
        r.done().await;
    }).await;
}

/// 沒有音量服務的：畫面知道不能調，調了也不會送。有的只在使用者動了才送。
#[tokio::test]
async fn volume_belongs_to_the_player() {
    each(kinds(), |k| async move {
        let r = Kit::with(k, 1, 100.0, |c| c.volume = false).await;
        assert_eq!(r.state()["far"]["adjustable"], false);
        r.p.set_volume(20.0).await.unwrap();
        r.calm().await;
        assert_eq!(r.fake.now().volume, 50);
        r.done().await;
        let r = Kit::with(k, 1, 100.0, |c| c.volume_max = 60).await;
        assert_eq!((r.state()["far"]["adjustable"].as_bool(), r.state()["volume"].as_f64(), r.p.volume()), (Some(true), Some(50.0), 50.0));
        for v in [80.0, 40.0, 20.0] {
            r.p.set_volume(v).await.unwrap();
            assert_eq!(r.state()["volume"], v);
        }
        assert!(r.fake.until(LONG, |n| n.volume == 12).await);
        r.calm().await;
        assert_eq!(r.state()["volume"], 20.0);
        // 靜音著調：先解除
        r.fake.others(Other::Volume(30));
        r.until("跟上", |s| s["volume"] == 50.0).await;
        r.p.stop().await;
    }).await;
}

// ---------- 整晚 ----------

/// 四百倍速的八小時：130 首，中間一直斷線、播完就停、重開。照順序播完，每首剛好一次。
#[tokio::test]
async fn a_whole_night() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 400.0 }).to_vec(), |k| async move {
        let r = Kit::new(k, 130, 222.0).await;
        r.p.play((1..=130).collect(), 0, false).await.unwrap();
        let seed = std::env::var("SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(7);
        let (mut rng, halts) = (fastrand::Rng::with_seed(seed), [Halt::End, Halt::Start, Halt::Next, Halt::First, Halt::Blank]);
        // 同一台停下來的樣子都一樣
        let halt = halts[rng.usize(0..5)];
        let (start, mut boots, mut down) = (Instant::now(), 0, Instant::now());
        // 用掉的記憶體；模擬機自己也在同一個程序裡
        #[cfg(unix)]
        let used = || String::from_utf8_lossy(&std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().unwrap().stdout).trim().parse::<i64>().unwrap() / 1024;
        #[cfg(not(unix))]
        let used = || 0i64;
        let mut early = 0;
        while r.state()["idle"] != true {
            if early == 0 && r.state()["index"].as_i64() >= Some(30) {
                early = used();
            }
            assert!(start.elapsed() < Duration::from_secs(280), "{k:?} {} {:?}", r.state(), r.events());
            sleep(ms(rng.u64(300..1500))).await;
            match rng.u32(0..10) {
                0..4 => {
                    let n = ms(rng.u64(50..900));
                    down = Instant::now() + n + ms(500);
                    r.fake.refuse(n);
                }
                // 斷線途中又重開的，沒有人知道它播到哪裡才重開
                4 if Instant::now() > down && r.state()["index"].as_i64() < Some(128) => {
                    r.fake.reboot(ms(rng.u64(50..500)), rng.bool());
                    boots += 1;
                }
                5..8 => r.fake.faults(|f| f.halt = Some(halt)),
                _ => r.fake.faults(|f| f.halt = None),
            }
        }
        eprintln!("{k:?} {:?} 重開 {boots}，斷線 {}，接下一首 {}，第 30 首時 {early} MB，播完 {} MB", start.elapsed(), r.happened("lost"), r.happened("kick"), used());
        assert!(used() - early < 60, "記憶體一直長");
        assert_eq!(r.played(), (1..=130).collect::<Vec<_>>(), "{k:?} {halt:?} {:#?} {:?}", r.p.far.log().iter().rev().take(6).collect::<Vec<_>>(), r.fake.played().iter().rev().take(4).collect::<Vec<_>>());
        let mut heard: Vec<i64> = r.fake.played().iter().map(|p| r.shop.whose(&p.uri).unwrap()).collect();
        heard.dedup();
        assert_eq!(heard, (1..=130).collect::<Vec<_>>(), "{k:?} 順序");
        assert!(r.list().len() <= 3 && r.p.far.log().len() < 3000);
        assert_eq!(r.happened("gaveup") + r.happened("taken"), 0, "{k:?} {:?}", r.events());
        r.done().await;
    }).await;
}

// ---------- 和電腦輪流 ----------

/// 真的 mpv（無聲輸出）與播放機來回切：從同一秒接著播，不會兩邊一起響，音量各自獨立。
#[tokio::test]
async fn moves_between_the_computer_and_the_player() {
    let Some(mpv) = common::mpv() else { return };
    let dir = tempfile::tempdir().unwrap();
    let files: Vec<String> = (1..=3).map(|i| {
        let f = dir.path().join(format!("{i}.wav"));
        std::fs::write(&f, wav(40.0, 8000, 300.0)).unwrap();
        f.to_str().unwrap().to_string()
    }).collect();
    struct Both(Home, Vec<String>);
    impl Host for Both {
        fn lookup(&self, id: i64) -> Result<(String, String), String> { Ok((self.1[id as usize - 1].clone(), "wav".into())) }
        fn changed(&self, _: bool) {}
        fn played(&self, id: i64) { self.0.played(id) }
        fn source(&self) -> Option<Arc<dyn Source>> { self.0.source() }
    }
    for like in Like::ALL {
        let k = Kind { like, lag: ms(0), speed: 1.0 };
        let shop = Shop::new(3, 40.0);
        let home = Arc::new(Both(Home { shop: shop.clone(), played: Mutex::default(), told: AtomicUsize::new(0) }, files.clone()));
        let fake = Fake::start(Config { like, ..Config::default() }).unwrap();
        let p = Player::new(mpv.clone(), home.clone(), Some(&json!({"volume": 37.0, "device": "auto"})), true);
        pace(&p, &fake, k);
        p.start().await.unwrap();
        let until = async |what: &str, f: &dyn Fn(&Value) -> bool| {
            let end = Instant::now() + LONG;
            while !f(&p.state()) {
                assert!(Instant::now() < end, "{like:?} {what} {} {:?}", p.state(), fake.now());
                sleep(ms(5)).await;
            }
        };
        let mpv_idle = async || p.poke(json!(["get_property", "idle-active"])).await.unwrap() == true;
        p.play(vec![1, 2, 3], 1, false).await.unwrap();
        until("電腦在播", &on(1)).await;
        p.seek(22.0).await.unwrap();
        until("過半", &|s| s["pos"].as_f64().unwrap() > 22.0 && s["out"]["track"].is_object()).await;
        // 找不到的：電腦照播
        let r = p.set_output(Some("lumin/uuid:沒有".into()), None, false).await;
        assert_eq!((r, p.device().as_str(), p.playing()), (Err("找不到這台播放機".into()), "auto", true));
        p.far.add(&fake.url()).await.unwrap();
        p.set_output(Some(device(&fake)), None, false).await.unwrap();
        assert!(mpv_idle().await, "電腦要停下來");
        let ok = fake.until(LONG, |n| n.transport == Transport::Playing && n.seconds >= 22.0 && n.seconds < 26.0).await;
        assert!(ok, "{like:?} {:?} {}", fake.now(), p.state());
        until("跟上", &|s| on(1)(s) && s["pos"].as_f64().unwrap() >= 22.0).await;
        let s = p.state();
        assert_eq!((&s["volume"], &s["out"], &s["device_name"], &p.settings()["volume"], &p.settings()["device"]), (&json!(50.0), &json!({}), &json!("模擬 LUMIN"), &json!(37.0), &json!("auto")));
        assert!(mpv_idle().await && s["level"].is_null());
        // 播放機那邊調的音量不能帶回電腦
        p.set_volume(80.0).await.unwrap();
        assert!(fake.until(LONG, |n| n.volume == 80).await);
        // 電腦的濾鏡、獨占都不能讓 mpv 出聲
        p.refilter().await.unwrap();
        p.set_output(None, Some(true), false).await.unwrap();
        p.set_output(None, Some(false), false).await.unwrap();
        p.doze().await;
        assert!(mpv_idle().await && p.playing());
        // mpv 當掉，和播放機無關
        let _ = p.poke(json!(["quit", 1])).await;
        sleep(ms(300)).await;
        assert!(p.playing() && p.state()["error"].is_null(), "{}", p.state());
        // 開輸出選單會把 mpv 重新開起來：播放機照播，位置照走
        p.devices().await.unwrap();
        let was = p.position().0;
        until("照走", &|s| on(1)(s) && s["pos"].as_f64().unwrap() >= was + 1.0).await;
        let at = p.position().0;
        p.set_output(Some("auto".into()), None, false).await.unwrap();
        assert_ne!(fake.now().transport, Transport::Playing, "它停了才出聲");
        until("換回電腦", &|s| on(1)(s) && s["out"]["track"].is_object()).await;
        let s = p.state();
        assert!((at - 1.5..at + 4.0).contains(&s["pos"].as_f64().unwrap()), "{at} {s}");
        assert_eq!((&s["volume"], &s["out"]["volume"], &s["far"], &s["device"]), (&json!(37.0), &json!(37.0), &Value::Null, &json!("auto")));
        assert_eq!(home.0.played.lock().unwrap().clone(), [2], "過半只算一次");
        // 停著的時候切：兩邊都不出聲，位置留著
        p.toggle().await.unwrap();
        let at = p.position().0;
        p.set_output(Some(device(&fake)), None, false).await.unwrap();
        sleep(ms(400)).await;
        assert!(!p.playing() && fake.now().transport == Transport::Stopped && (p.position().0 - at).abs() < 0.5);
        p.toggle().await.unwrap();
        assert!(fake.until(LONG, |n| n.transport == Transport::Playing && n.seconds >= at.floor()).await);
        until("播放機", &on(1)).await;
        p.toggle().await.unwrap();
        assert!(fake.until(LONG, |n| n.transport == Transport::Paused).await);
        p.set_output(Some("auto".into()), None, false).await.unwrap();
        sleep(ms(300)).await;
        assert!(!p.playing() && mpv_idle().await);
        p.toggle().await.unwrap();
        until("電腦", &|s| on(1)(s) && s["out"]["track"].is_object()).await;
        // 連按好幾次：以最後一次為準，只有一邊有聲音
        for _ in 0..3 {
            let (a, b) = (p.set_output(Some(device(&fake)), None, false), async { sleep(ms(5)).await; p.set_output(Some("auto".into()), None, false).await });
            let (a, b) = tokio::join!(a, b);
            a.and(b).unwrap();
        }
        sleep(ms(600)).await;
        assert!(p.device() == "auto" && fake.now().transport != Transport::Playing && p.playing());
        // 切過去馬上關掉
        p.set_output(Some(device(&fake)), None, false).await.unwrap();
        p.stop().await;
        sleep(ms(300)).await;
        assert_ne!(fake.now().transport, Transport::Playing);
        assert_eq!(p.settings()["far"]["id"], json!(device(&fake)), "下次開還是它");
        assert!(!shop.awake.load(SeqCst) && !shop.open.load(SeqCst));
    }
}

/// 上次選的播放機：開程式後在背景找，找不到就說在找，不跳回電腦；找到了也不自己出聲。
#[tokio::test]
async fn looks_for_the_last_one_after_a_restart() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        let fake = Fake::start(Config { like: k.like, ..Config::default() }).unwrap();
        fake.refuse(ms(900));
        let shop = Shop::new(3, 100.0);
        let home = Arc::new(Home { shop: shop.clone(), played: Mutex::default(), told: AtomicUsize::new(0) });
        let saved = json!({"device": HOME, "volume": 21.0, "far": {"id": device(&fake), "name": "客廳", "url": "http://127.0.0.1:1/x"}});
        let p = Player::new("沒有這個程式".into(), home.clone(), Some(&saved), true);
        pace(&p, &fake, k);
        p.restore(vec![1, 2, 3], 1);
        p.resume_from(&json!({"id": 2, "pos": 40.0, "dur": 100.0, "counted": true}));
        p.begin();
        let r = Kit { p, fake, shop, home, kind: k };
        assert_eq!((&r.state()["far"]["link"], &r.state()["device_name"], r.p.home().as_str()), (&json!("looking"), &json!("客廳"), HOME));
        r.until("找到", |s| s["far"]["link"] == "on").await;
        sleep(ms(300)).await;
        assert!(r.fake.count("Play") + r.fake.count("SeekId") + r.fake.count("DeleteAll") + r.fake.count("SetStandby") == 0);
        assert_eq!((r.state()["playing"].as_bool(), r.state()["pos"].as_f64()), (Some(false), Some(40.0)));
        r.p.toggle().await.unwrap();
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Playing && n.seconds >= 40.0).await);
        r.until("接著", on(1)).await;
        assert_eq!(r.played(), [] as [i64; 0], "上次算過了");
        r.listed(&[2, 3]).await;
        // Rondo 當掉又重開（沒有叫它停）：它還在播我們的，認回來，聲音不斷
        let (settings, at) = (r.p.settings(), r.p.resume());
        let Kit { p, fake, shop, home, .. } = r;
        drop(p);
        sleep(ms(300)).await;
        assert_eq!(fake.now().transport, Transport::Playing);
        shop.open.store(true, SeqCst);
        fake.forget();
        let p = Player::new("沒有這個程式".into(), home.clone(), Some(&settings), true);
        pace(&p, &fake, k);
        p.restore(vec![1, 2, 3], 1);
        p.resume_from(&at);
        p.begin();
        let r = Kit { p, fake, shop, home, kind: k };
        r.until("認回來", |s| s["playing"] == true && s["index"] == 1 && s["pos"].as_f64().unwrap() > 40.0).await;
        sleep(ms(300)).await;
        assert!(r.fake.count("SeekId") + r.fake.count("DeleteAll") + r.fake.count("Insert") == 0 && r.fake.played().is_empty(), "{:?}", r.fake.calls().last());
        r.done().await;
    }).await;
}

// ---------- 整個程式 ----------

/// 真的 App、真的給檔小伺服器、模擬的播放機：選得到、位元組相同、換位址會換清單、音量不帶來帶去、重開還是它。
#[tokio::test]
async fn the_whole_app() {
    if common::mpv().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (data, music) = (tmp.path().join("資料"), tmp.path().join("音樂"));
    std::fs::create_dir_all(&data).unwrap();
    for i in 1..=4 {
        common::make(&music.join(format!("專輯/{i}.flac")), 30.0, 200 * i, &[("title", &format!("曲{i}")), ("artist", "歌手"), ("composer", "作曲家"), ("album", "專輯"), ("track", &i.to_string())]);
    }
    let fake = Fake::start(Config { speed: 4.0, name: "客廳".into(), ..Config::default() }).unwrap();
    let r = Rig::new(&data, None).await.unwrap();
    let app = r.app.clone();
    pace(&app.player, &fake, Kind { like: Like::Upmpdcli, lag: ms(0), speed: 4.0 });
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    until("掃描完", async || { let s = app.scan_state(); s["result"].is_object() && s["running"] == false }).await;
    let mut all: Vec<(String, i64)> = r.json("/api/tracks?limit=9").await.as_array().unwrap().iter().map(|t| (t["title"].as_str().unwrap().into(), t["id"].as_i64().unwrap())).collect();
    all.sort();
    let ids: Vec<i64> = all.into_iter().map(|x| x.1).collect();
    r.post("/api/do/volume", r#"{"to": 35}"#).await;

    // 清單馬上回來，播放機在背景找到後再說一聲
    let mut heard = app_events(&r).await;
    let t = Instant::now();
    let list = r.json("/api/outputs").await;
    assert!(t.elapsed() < ms(400) && list["devices"].as_array().unwrap().iter().all(|d| d["far"].is_null()), "{list}");
    heard.wait("outputs").await;
    let list = r.json("/api/outputs").await;
    let it = list["devices"].as_array().unwrap().iter().find(|d| d["far"] == true).unwrap().clone();
    assert_eq!((&it["name"], &it["description"], &it["on"], &list["device"]), (&json!(device(&fake)), &json!("客廳"), &json!(true), &json!("auto")));
    // 用 IP 加：位址不對的說找不到
    assert_eq!(r.post("/api/outputs/at", &json!({"at": "127.0.0.9"}).to_string()).await.0, 404);
    assert_eq!(r.post("/api/outputs/at", "{}").await.0, 400);
    assert_eq!(r.post("/api/outputs/at", &json!({"at": fake.url()}).to_string()).await, (200, json!({"name": device(&fake)})));

    let pick = json!({"device": device(&fake)}).to_string();
    assert_eq!(r.post("/api/do/output", &pick).await.0, 200);
    assert_eq!(r.post("/api/do/play", &json!({"ids": ids}).to_string()).await.0, 200);
    until("第二首", async || app.player.state()["index"] == 1 && app.player.playing()).await;
    // 收到的和檔案一個位元組都不差
    let uri = fake.played()[0].uri.clone();
    assert!(fake.body(&uri) == Some(std::fs::read(music.join("專輯/1.flac")).unwrap()));
    let s = app.player.state();
    assert_eq!((&s["far"]["sent"]["converted"], &s["far"]["sent"]["codec"]), (&json!(false), &json!("FLAC")));
    until("它說的格式", async || app.player.state()["far"]["details"]["rate"] == 44100).await;
    let p = fake.player().await.unwrap();
    let e = p.read(fake.now().id.unwrap()).await.unwrap();
    let t = lumin::Track::read(&e.metadata).unwrap();
    assert_eq!((t.title.as_str(), t.artists.as_slice(), t.album.as_str(), t.composers.as_slice(), t.rate), ("曲2", &["歌手".to_string()][..], "專輯", &["作曲家".to_string()][..], Some(44100)));
    // 固定音量對播放機是突然最大聲，不行；睡眠時待機可以關
    assert_ne!(r.post("/api/do/output", r#"{"fixed": true}"#).await.0, 200);
    assert_eq!(r.post("/api/do/output", r#"{"rest": false}"#).await.0, 200);
    assert_eq!((fake.count("SetVolume"), r.json("/api/outputs").await["rest"].as_bool()), (0, Some(false)));

    // 給檔的換了位址（這裡是換埠）：清單的網址全部換掉
    let old = app.feed.base().unwrap();
    app.feed.close();
    // 放開連接埠要一下子
    let _busy = loop {
        match std::net::TcpListener::bind(old.trim_start_matches("http://")) { Ok(l) => break l, Err(_) => sleep(ms(10)).await }
    };
    app.feed.open(&app, "127.0.0.1".parse().unwrap(), &[]).await.unwrap();
    let new = app.feed.base().unwrap();
    assert_ne!(old, new);
    until("換好網址", async || { let n = fake.now(); fake.uris().iter().skip(n.ids.iter().position(|i| Some(*i) == n.id).unwrap_or(0) + 1).all(|u| u.starts_with(&new)) }).await;
    server::within(60, "播完", async || app.player.state()["idle"] == true).await;
    let plays: i64 = r.json("/api/tracks?limit=9").await.as_array().unwrap().iter().map(|t| t["plays"].as_i64().unwrap_or(0)).sum();
    assert_eq!(plays, 4);

    // 切回電腦：音量和之前完全一樣
    r.post("/api/do/volume", r#"{"to": 60}"#).await;
    assert!(fake.until(LONG, |n| n.volume == 60).await);
    assert_eq!(r.post("/api/do/output", r#"{"device": "auto"}"#).await.0, 200);
    assert_eq!((app.player.volume(), app.feed.base(), fake.now().volume), (35.0, None, 60));
    assert_eq!(r.post("/api/do/output", &pick).await.0, 200);
    until("又連上", async || app.player.state()["far"]["link"] == "on").await;
    assert_eq!(app.player.volume(), 60.0);
    // 關掉：播到一半的停下來，下次還是它、停在那裡、不出聲
    r.post("/api/do/goto", r#"{"index": 2}"#).await;
    until("第三首", async || { let s = app.player.state(); s["index"] == 2 && s["pos"].as_f64().unwrap() > 3.0 }).await;
    drop(app);
    r.stop().await;
    assert_ne!(fake.now().transport, Transport::Playing);
    let r = Rig::new(&data, None).await.unwrap();
    until("找回來", async || r.app.player.state()["far"]["link"] == "on").await;
    let s = r.app.player.state();
    assert_eq!((&s["device"], &s["index"], &s["playing"], r.app.player.far.rest()), (&json!(device(&fake)), &json!(2), &json!(false), false));
    assert!(s["pos"].as_f64().unwrap() >= 3.0 && fake.now().transport != Transport::Playing, "{s}");
    r.stop().await;
}

struct Events(tokio::net::TcpStream);

async fn app_events(r: &Rig) -> Events {
    Events(r.ws().await)
}

impl Events {
    /// 等到這一種訊息。
    async fn wait(&mut self, kind: &str) {
        use tokio::io::AsyncReadExt;
        let all = async {
            loop {
                let _ = self.0.read_u8().await.unwrap();
                let n = match self.0.read_u8().await.unwrap() { 126 => self.0.read_u16().await.unwrap() as usize, 127 => self.0.read_u64().await.unwrap() as usize, n => n as usize };
                let mut b = vec![0; n];
                self.0.read_exact(&mut b).await.unwrap();
                if serde_json::from_slice::<Value>(&b).is_ok_and(|m| m["type"] == kind) {
                    return;
                }
            }
        };
        tokio::time::timeout(LONG, all).await.expect("等不到");
    }
}

/// 真的播放機（upmpdcli + mpd）：由 `tests/lumin-real.sh` 開。
#[tokio::test]
async fn real() {
    let (Ok(ip), Ok(name)) = (std::env::var("LUMIN_REAL"), std::env::var("LUMIN_NAME")) else { return };
    let shop = Shop::new(0, 1.0);
    for i in 1..=8 {
        shop.songs.lock().unwrap().insert(i, (7.0, wav(7.0, 44100, 200.0 + 30.0 * i as f64)));
    }
    let home = Arc::new(Home { shop: shop.clone(), played: Mutex::default(), told: AtomicUsize::new(0) });
    let p = Player::new("沒有這個程式".into(), home.clone(), None, true);
    let id = p.far.add(&ip).await.unwrap();
    assert!(p.far_list().iter().any(|d| d["description"] == *name), "{:?}", p.far_list());
    p.set_output(Some(id), None, false).await.unwrap();
    let until = async |what: &str, f: &dyn Fn(&Value) -> bool| {
        let end = Instant::now() + Duration::from_secs(40);
        while !f(&p.state()) {
            assert!(Instant::now() < end, "{what} {} {:?} {:#?}", p.state(), home.played.lock().unwrap(), p.far.log());
            sleep(ms(20)).await;
        }
    };
    until("連上", &|s| s["far"]["link"] == "on").await;
    let (loud, t) = (p.volume(), Instant::now());
    p.play((1..=5).collect(), 0, false).await.unwrap();
    until("第一首", &on(0)).await;
    eprintln!("按下到有秒數 {:?}", t.elapsed());
    for i in 1..5 {
        until("下一首", &on(i)).await;
    }
    until("播完", &|s| s["idle"] == true).await;
    eprintln!("五首 35 秒，實際 {:?}", t.elapsed());
    assert_eq!(home.played.lock().unwrap().clone(), [1, 2, 3, 4, 5], "{:#?}", p.far.log());
    let odd: Vec<_> = p.far.log().into_iter().filter(|e| e.kind != "on").collect();
    assert!(odd.is_empty(), "{odd:?}");
    // 中間一首拿不到（404）：mpd 有時停住、有時自己跳過，兩種都要接下去，那首不算次數、記一筆
    home.played.lock().unwrap().clear();
    let before = p.far.log().len();
    p.play((1..=4).collect(), 0, false).await.unwrap();
    until("第一首", &on(0)).await;
    shop.lost.lock().unwrap().insert(3);
    shop.files[0].remove("3.wav");
    until("第四首", &on(3)).await;
    until("播完", &|s| s["idle"] == true).await;
    let log: Vec<_> = p.far.log()[before..].iter().map(|e| (e.kind, e.nth)).collect();
    eprintln!("拿不到第三首：{log:?}");
    assert_eq!((home.played.lock().unwrap().clone(), log.iter().filter(|e| e.0 == "failed").collect::<Vec<_>>()), (vec![1, 2, 4], vec![&("failed", 2)]));
    shop.lost.lock().unwrap().clear();
    let before = p.far.log().len();
    // 暫停、跳、改佇列
    p.play((1..=6).collect(), 0, false).await.unwrap();
    until("第一首", &on(0)).await;
    p.toggle().await.unwrap();
    sleep(Duration::from_secs(4)).await;
    assert_eq!(p.state()["playing"], false, "{}", p.state());
    p.seek(5.0).await.unwrap();
    p.toggle().await.unwrap();
    until("繼續", &|s| on(0)(s) && s["pos"].as_f64().unwrap() >= 5.0).await;
    p.next().await.unwrap();
    p.next().await.unwrap();
    until("第三首", &on(2)).await;
    p.add(vec![8], true).await.unwrap();
    p.remove(4).await.unwrap();
    p.shift_to(5, 6, 4).await.unwrap();
    until("第八首", &|s| on(3)(s) && s["track"] == 8).await;
    p.prev().await.unwrap();
    until("回到第三首", &on(2)).await;
    p.goto(4).await.unwrap();
    until("最後一首", &on(4)).await;
    let last = p.queue().0[4];
    p.set_sleep(Some(Sleep::Track)).await.unwrap();
    until("播完", &|s| s["idle"] == true).await;
    assert_eq!(home.played.lock().unwrap().last(), Some(&last));
    assert_eq!(p.volume(), loud, "音量沒有動過");
    // 半路關掉
    p.play(vec![1, 2], 0, false).await.unwrap();
    until("第一首", &on(0)).await;
    p.stop().await;
    let q = lumin::Player::new(lumin::ssdp::at(&ip, &lumin::ssdp::Search::default()).await.unwrap());
    sleep(ms(1500)).await;
    assert_ne!(q.transport().await.unwrap(), Transport::Playing);
    let odd: Vec<_> = p.far.log().into_iter().skip(before).filter(|e| !["on", "rest", "wake"].contains(&e.kind)).collect();
    assert!(odd.is_empty(), "{odd:?}");
}

/// 硬碟睡著了：等它醒來再播同一首，不是一路跳過去；等太久才換下一首。
#[tokio::test]
async fn a_sleeping_disk_is_waited_for() {
    each(kinds(), |k| async move {
        let r = Kit::new(k, 3, 30.0).await;
        r.shop.broken.lock().unwrap().insert(1, "硬碟沒有回應".into());
        r.p.play(vec![1, 2], 0, false).await.unwrap();
        r.until("說在等", |s| s["slow"] == true).await;
        sleep(ms(500)).await;
        assert_eq!((r.state()["index"].as_i64(), r.happened("failed")), (Some(0), 0));
        r.shop.broken.lock().unwrap().clear();
        r.sounding(1).await;
        r.until("醒了", |s| on(0)(s) && s["slow"] == false).await;
        r.done().await;
    }).await;
}

/// 播完之後電台才補進來：接著播。清單補歌只加在後面，正在播的不動。
#[tokio::test]
async fn the_radio_keeps_going() {
    each(kinds(), |k| async move {
        let r = Kit::new(k, 9, 20.0).await;
        r.p.play(vec![1, 2], 0, false).await.unwrap();
        r.until("第二首", on(1)).await;
        assert!(r.p.ending());
        assert!(r.p.extend(vec![3], || true).await.unwrap());
        r.until("第三首", on(2)).await;
        r.until("播完", |s| s["idle"] == true).await;
        assert!(r.p.extend(vec![4, 5], || true).await.unwrap());
        r.until("第四首", on(3)).await;
        // 剛播完就按了暫停的，不能自己又接下去
        r.until("播完", |s| s["idle"] == true).await;
        r.p.set_playing(false).await.unwrap();
        assert!(r.p.extend(vec![6], || true).await.unwrap());
        r.calm().await;
        assert_eq!((r.played(), r.fake.now().transport), (vec![1, 2, 3, 4, 5], Transport::Stopped), "{k:?}");
        r.done().await;
    }).await;
}

/// 叫不醒的：說清楚，停在原地。
#[tokio::test]
async fn a_player_that_will_not_wake() {
    let k = Kind { like: Like::Upmpdcli, lag: ms(0), speed: 1.0 };
    // 不是 LUMIN，沒有另外的 UDP 指令可以試
    let r = Kit::with(k, 2, 60.0, |c| (c.standby, c.maker, c.model, c.name) = (true, "別牌".into(), "X".into(), "X".into())).await;
    r.fake.faults(|f| (f.asleep, f.deaf) = (Asleep::Fails, true));
    r.p.play(vec![1, 2], 0, false).await.unwrap();
    r.until("說了", |s| s["error"] == "播放機叫不醒").await;
    r.calm().await;
    assert_eq!((r.state()["playing"].as_bool(), r.state()["far"]["why"].as_str(), r.fake.count("SeekId")), (Some(false), Some("standby"), 0));
    r.done().await;
}

/// 播放機很快地重開好幾次，快到沒有發現斷線，清單正在補的時候也是：清單空了是因為重開，不是別人清掉的，要自己接著播。
#[tokio::test]
async fn quick_reboots_are_not_someone_else() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 20.0 }).to_vec(), |k| async move {
        let mut rng = fastrand::Rng::with_seed(7);
        let r = Kit::new(k, 30, 300.0).await;
        r.p.play((1..=30).collect(), 0, false).await.unwrap();
        r.sounding(1).await;
        for n in 0..40 {
            // 至少看過一次它在播，再重開
            r.until("在播", |s| s["playing"] == true && s["far"]["details"].is_object()).await;
            // 每個動作慢一點，重開才會剛好落在問狀態和問清單的中間
            r.fake.faults(|f| f.slow = ms(15));
            sleep(ms(rng.u64(..250))).await;
            r.fake.reboot(ms(0), false);
            r.fake.faults(|f| f.slow = ms(0));
            r.sounding(1 + r.state()["index"].as_i64().unwrap()).await;
            assert_eq!((r.happened("taken"), r.state()["playing"].as_bool()), (0, Some(true)), "{k:?} 第 {n} 次 {:?}", r.events());
        }
        // 真的有人清掉的還是讓給他
        r.until("在播", |s| s["pos"].as_f64().unwrap() > 1.0).await;
        r.calm().await;
        r.fake.others(Other::Clear);
        r.until("讓給他", |s| s["playing"] == false && s["far"]["mine"] == false).await;
        r.done().await;
    }).await;
}

/// 網路資料夾斷了：不管播放機是停住還是一路跳過去，都停在該播的那首等，回來自己接著播，一首都不少。
#[tokio::test]
async fn an_unreachable_folder_stops_the_queue_in_place() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: k.speed.min(20.0), ..k }, 9, 40.0).await;
        r.p.play((1..=9).collect(), 0, false).await.unwrap();
        r.listed(&(1..=9).collect::<Vec<_>>()).await;
        r.until("第二首", on(1)).await;
        sleep(ms(60)).await;
        // 第三首可能已經先拿好了，從第四首開始都拿不到；第九首在別的資料夾
        let all: Vec<i64> = (4..=8).collect();
        r.shop.folder(&all, false);
        r.until("說了", |s| s["error"] == "連不到這個資料夾" && s["far"]["why"] == "folder").await;
        r.calm().await;
        r.calm().await;
        let s = r.state();
        assert_eq!((s["index"].as_i64(), &s["error"], r.fake.now().transport), (Some(3), &json!("連不到這個資料夾"), Transport::Stopped), "{k:?} {:?}", r.events());
        assert_eq!((r.played(), r.happened("folder"), r.happened("failed")), (vec![1, 2, 3], 1, 0), "{k:?} {:?}", r.events());
        r.shop.folder(&all, true);
        r.until("回來了", on(3)).await;
        r.until("播完", |s| s["idle"] == true).await;
        assert_eq!((r.played(), r.state()["error"].clone()), ((1..=9).collect(), Value::Null), "{k:?} {:?}", r.events());
        // 等的時候按暫停：回來也不出聲
        r.shop.folder(&all, false);
        r.p.goto(4).await.unwrap();
        r.until("等", |s| s["far"]["why"] == "folder").await;
        let t = Instant::now();
        r.p.toggle().await.unwrap();
        assert!(t.elapsed() < ms(100) && r.state()["playing"] == false);
        r.shop.folder(&all, true);
        r.calm().await;
        assert_eq!((r.fake.now().transport, r.state()["playing"].as_bool()), (Transport::Stopped, Some(false)), "{k:?}");
        r.p.toggle().await.unwrap();
        r.sounding(5).await;
        r.done().await;
    }).await;
}

/// 等太久（真的是十分鐘）就停在原地，之後回來也不突然出聲。
#[tokio::test]
async fn an_unreachable_folder_is_not_waited_for_forever() {
    let shop = Shop::new(3, 40.0);
    let home = Arc::new(Home { shop: shop.clone(), played: Mutex::default(), told: AtomicUsize::new(0) });
    let k = Kind { like: Like::OpenHome, lag: ms(0), speed: 10.0 };
    let fake = Fake::start(Config { like: k.like, speed: k.speed, ..Config::default() }).unwrap();
    let p = Player::new("沒有這個程式".into(), home.clone(), None, true);
    pace(&p, &fake, k);
    p.far.pace(|x| x.late = ms(500));
    p.far.add(&fake.url()).await.unwrap();
    p.set_output(Some(device(&fake)), None, false).await.unwrap();
    let r = Kit { p, fake, shop, home, kind: k };
    r.shop.folder(&[1, 2, 3], false);
    r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
    r.until("算了", |s| s["playing"] == false).await;
    r.shop.folder(&[1, 2, 3], true);
    r.calm().await;
    assert_eq!((r.state()["index"].as_i64(), r.state()["error"].as_str(), r.fake.count("SeekId")), (Some(0), Some("連不到這個資料夾"), 0));
    r.done().await;
}

/// 真的把音樂資料夾搬走再搬回來：停在該播的那首、說是資料夾，回來接著播。
#[tokio::test]
async fn a_real_folder_goes_away_and_comes_back() {
    if common::mpv().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let (data, music, gone) = (tmp.path().join("資料"), tmp.path().join("音樂"), tmp.path().join("不見了"));
    std::fs::create_dir_all(&data).unwrap();
    for i in 1..=5 {
        common::make(&music.join(format!("專輯/{i}.flac")), 16.0, 200 * i, &[("title", &format!("曲{i}")), ("album", "專輯"), ("track", &i.to_string())]);
    }
    let fake = Fake::start(Config { speed: 4.0, like: Like::OpenHome, ..Config::default() }).unwrap();
    let r = Rig::new(&data, None).await.unwrap();
    let app = r.app.clone();
    pace(&app.player, &fake, Kind { like: Like::OpenHome, lag: ms(0), speed: 4.0 });
    assert_eq!(r.post("/api/folders", &json!({"folders": [music]}).to_string()).await.0, 200);
    until("掃描完", async || { let s = app.scan_state(); s["result"].is_object() && s["running"] == false }).await;
    let ids: Vec<i64> = r.json("/api/tracks?limit=9").await.as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
    app.player.far.add(&fake.url()).await.unwrap();
    assert_eq!(r.post("/api/do/output", &json!({"device": device(&fake)}).to_string()).await.0, 200);
    assert_eq!(r.post("/api/do/play", &json!({"ids": ids}).to_string()).await.0, 200);
    let t = Instant::now();
    while !on(1)(&app.player.state()) {
        assert!(t.elapsed() < LONG, "{} {:?} {:#?}", app.player.state(), fake.now(), app.player.far.log());
        sleep(ms(10)).await;
    }
    common::mv(&music, &gone);
    until("說了", async || app.player.state()["error"] == "連不到這個資料夾").await;
    let at = app.player.state()["index"].as_i64().unwrap();
    assert!((1..=3).contains(&at), "{at}");
    sleep(Duration::from_secs(1)).await;
    assert_eq!((app.player.state()["index"].as_i64(), app.player.queue().0.len()), (Some(at), 5));
    common::mv(&gone, &music);
    until("回來了", async || { let s = app.player.state(); on(at)(&s) && s["error"].is_null() }).await;
    server::within(60, "播完", async || app.player.state()["idle"] == true).await;
    let plays: Vec<i64> = r.json("/api/tracks?limit=9").await.as_array().unwrap().iter().map(|t| t["plays"].as_i64().unwrap_or(0)).collect();
    assert_eq!(plays, [1; 5], "{:?} {:#?} {:#?}", app.player.queue(), app.player.far.log(), fake.played());
    drop(app);
    r.stop().await;
}

// ---------- 剛按下去、還沒開始播的那一小段 ----------

/// 硬碟慢，歌還沒開始播就調了音量、拉了進度、按了暫停：按的都算數，歌照樣播。
#[tokio::test]
async fn pressing_before_it_starts() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 3, 300.0).await;
        *r.shop.slow.lock().unwrap() = ms(300);
        r.p.play(vec![1, 2], 0, false).await.unwrap();
        sleep(ms(60)).await;
        r.p.set_volume(20.0).await.unwrap();
        r.sounding(1).await;
        assert!(r.fake.until(LONG, |n| n.volume == 20).await);
        r.p.goto(1).await.unwrap();
        sleep(ms(60)).await;
        r.p.seek(120.0).await.unwrap();
        let ok = r.fake.until(LONG, |n| r.shop.whose(&n.uri) == Some(2) && n.transport == Transport::Playing && n.seconds >= 120.0).await;
        assert!(ok, "{k:?} {:?} {}", r.fake.now(), r.state());
        r.p.goto(0).await.unwrap();
        sleep(ms(60)).await;
        r.p.toggle().await.unwrap();
        r.calm().await;
        assert!(r.fake.now().transport != Transport::Playing && r.state()["playing"] == false, "{k:?} {:?} {}", r.fake.now(), r.state());
        r.p.toggle().await.unwrap();
        r.sounding(1).await;
        r.p.stop().await;
    }).await;
}

/// 播放機說的狀態慢一點：接手之後馬上清空，也要停下來。
#[tokio::test]
async fn clearing_right_after_taking_over() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 5, 300.0).await;
        r.fake.others(theirs(&r, 0));
        r.fake.others(Other::Play(1));
        r.calm().await;
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.sounding(1).await;
        r.p.clear().await.unwrap();
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Stopped && n.ids.is_empty()).await, "{k:?} {:?}", r.fake.now());
        // 換了一份清單又清空
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.sounding(1).await;
        r.p.clear().await.unwrap();
        r.p.play(vec![4, 5], 0, false).await.unwrap();
        r.sounding(4).await;
        r.p.clear().await.unwrap();
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Stopped).await, "{k:?} {:?}", r.fake.now());
        r.done().await;
    }).await;
}

/// 改點最後一首，它的檔案卻不見了：前一首也要停，不會畫面說停了還在響。
#[tokio::test]
async fn a_missing_last_song_leaves_silence() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 2, 300.0).await;
        r.shop.broken.lock().unwrap().insert(2, "找不到這個檔案".into());
        r.p.play(vec![1, 2], 0, false).await.unwrap();
        r.sounding(1).await;
        r.p.goto(1).await.unwrap();
        r.until("停了", |s| s["idle"] == true).await;
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Stopped).await, "{k:?} {:?}", r.fake.now());
        assert_eq!(r.state()["error"], "找不到這個檔案");
        r.done().await;
    }).await;
}

/// 剛改過清單時問到的還是舊的，不能當成別人加了、刪了，把佇列改掉。
#[tokio::test]
async fn an_old_list_does_not_change_the_queue() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 40, 300.0).await;
        r.p.play((1..=20).collect(), 9, false).await.unwrap();
        r.listed(&(10..=20).collect::<Vec<_>>()).await;
        let new: Vec<i64> = (21..=34).collect();
        for _ in 0..3 {
            r.p.play((1..=13).collect(), 9, false).await.unwrap();
            r.sounding(10).await;
            r.p.toggle().await.unwrap();
            r.until("暫停", |s| s["playing"] == false).await;
            r.p.remove(9).await.unwrap();
            sleep(ms(40)).await;
            r.p.play(new.clone(), 13, false).await.unwrap();
            r.sounding(34).await;
            r.listed(&[34]).await;
            r.calm().await;
            assert_eq!((r.p.queue(), r.list()), ((new.clone(), 13), vec![34]), "{k:?} {:?}", r.events());
        }
        assert_eq!(r.happened("added") + r.happened("removed"), 0, "{k:?} {:?}", r.events());
        r.done().await;
    }).await;
}

/// 別人剛清掉清單就按下一首：不是那首歌播不了，不能一首一首跳過。
#[tokio::test]
async fn next_right_after_others_clear() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 8, 300.0).await;
        r.p.play((1..=8).collect(), 0, false).await.unwrap();
        r.listed(&(1..=8).collect::<Vec<_>>()).await;
        r.calm().await;
        r.fake.others(Other::Clear);
        r.p.play((3..=8).collect(), 0, false).await.unwrap();
        r.sounding(3).await;
        r.listed(&(3..=8).collect::<Vec<_>>()).await;
        r.calm().await;
        let s = r.state();
        assert!(s["index"] == 0 && s["playing"] == true && s["error"].is_null(), "{k:?} {s} {:?}", r.events());
        assert_eq!(r.happened("reject") + r.happened("failed"), 0, "{k:?} {:?}", r.events());
        r.done().await;
    }).await;
}

/// 斷線時按了播放，接回來才發現清單被換掉：照使用者按的播。
#[tokio::test]
async fn pressing_play_beats_a_replaced_list() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 5, 300.0).await;
        r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
        r.sounding(1).await;
        r.fake.refuse(ms(400));
        r.fake.others(Other::Clear);
        r.fake.others(theirs(&r, 0));
        r.p.goto(2).await.unwrap();
        r.sounding(3).await;
        r.until("跟上", on(2)).await;
        // 整台重開過也一樣，畫面不會先說停了
        r.fake.reboot(ms(300) + k.lag, false);
        r.p.goto(3).await.unwrap();
        let end = Instant::now() + ms(1500) + k.lag * 3;
        while Instant::now() < end {
            assert_eq!(r.state()["playing"], true, "{k:?} {:?}", r.events());
            sleep(ms(5)).await;
        }
        r.sounding(4).await;
        r.done().await;
    }).await;
}

// ---------- 離開 ----------

/// 播放機慢吞吞的時候按了暫停、睡眠定時到了，馬上關掉或換到別的輸出：叫它停的一定要送到。
#[tokio::test]
async fn leaving_before_it_has_stopped() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        for how in 0..3 {
            let r = Kit::new(k, 3, 300.0).await;
            r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
            r.sounding(1).await;
            r.until("第一首", on(0)).await;
            r.calm().await;
            r.fake.faults(|f| f.slow = ms(150));
            match how {
                0 => {
                    r.p.next().await.unwrap();
                    r.p.toggle().await.unwrap();
                }
                1 => {
                    r.p.set_sleep(Some(Sleep::At(Instant::now()))).await.unwrap();
                    r.p.doze().await;
                }
                _ => r.p.clear().await.unwrap(),
            }
            assert_eq!(r.state()["playing"], false);
            r.p.stop().await;
            sleep(ms(600)).await;
            assert_ne!(r.fake.now().transport, Transport::Playing, "{k:?} {how}");
        }
    }).await;
}

/// 換到另一台時原本那台剛好連不到：連得到之後要停下來，不會兩台一起響。
#[tokio::test]
async fn the_old_player_stops_even_if_it_was_away() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        let r = Kit::new(k, 3, 300.0).await;
        let other = Fake::start(Config { like: k.like, ..Config::default() }).unwrap();
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.sounding(1).await;
        r.until("第一首", on(0)).await;
        r.p.far.add(&other.url()).await.unwrap();
        r.fake.refuse(Duration::from_secs(3));
        r.p.set_output(Some(device(&other)), None, false).await.unwrap();
        assert!(other.until(LONG, |n| n.transport == Transport::Playing).await);
        assert!(r.fake.until(Duration::from_secs(8), |n| n.transport == Transport::Stopped).await, "{k:?} {:?}", r.fake.now());
        // 換回去時不能再被叫停
        r.p.far.pace(|x| x.search = r.fake.search());
        r.p.set_output(Some(device(&r.fake)), None, false).await.unwrap();
        r.sounding(1).await;
        r.calm().await;
        assert!(r.fake.now().transport == Transport::Playing && other.now().transport != Transport::Playing);
        r.p.stop().await;
    }).await;
}

/// 暫停還沒送到就改播別的：送不到的暫停不能之後又補上，把新的歌停掉。
#[tokio::test]
async fn an_undelivered_pause_is_dropped() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        let r = Kit::new(k, 4, 300.0).await;
        r.p.play(vec![1, 2], 0, false).await.unwrap();
        r.sounding(1).await;
        r.calm().await;
        // 一個動作最多等 600 毫秒。要的是「播放機收到了暫停，還沒回」；剛好撞上每秒問狀態的，問的那次先逾時，暫停還沒送就斷線，重來一次
        for n in 0.. {
            assert!(n < 20, "一直撞上問狀態 {:?}", r.events());
            let lost = r.happened("lost");
            r.fake.faults(|f| f.slow = ms(900));
            r.p.toggle().await.unwrap();
            while r.fake.came("Pause") == 0 && r.happened("lost") == lost {
                sleep(ms(5)).await;
            }
            if r.fake.came("Pause") == 1 {
                break;
            }
            r.fake.faults(|f| f.slow = ms(0));
            r.until("接回來才暫停", |s| s["playing"] == false && s["far"]["link"] == "on").await;
            r.calm().await;
            r.p.toggle().await.unwrap();
            r.sounding(1).await;
            r.calm().await;
            r.fake.forget();
        }
        r.p.play(vec![3, 4], 0, false).await.unwrap();
        r.fake.faults(|f| f.slow = ms(0));
        r.sounding(3).await;
        r.calm().await;
        // 晚到的那一次由播放機決定；不能自己再送一次
        assert_eq!(r.fake.count("Pause"), 1, "{k:?} {:?} {:?}", r.fake.now(), r.events());
        r.done().await;
    }).await;
}

/// 播到一半，後面的歌改了標籤：網址跟著換，照樣播得到，不會一首一首說播不了。
#[tokio::test]
async fn songs_changed_while_waiting_are_renewed() {
    each(kinds(), |k| async move {
        let r = Kit::new(k, 8, 100.0).await;
        r.p.play((1..=8).collect(), 0, false).await.unwrap();
        r.listed(&(1..=8).collect::<Vec<_>>()).await;
        r.sounding(1).await;
        (2..=8).for_each(|i| r.shop.change(i));
        r.until("第四首", on(3)).await;
        assert_eq!((r.played(), r.happened("failed")), (vec![1, 2, 3], 0), "{k:?} {:?}", r.events());
        r.done().await;
    }).await;
}

/// 剛換歌就拉進度：不能用前一首的長度算，拉過頭會變成播完，還多算好幾次。
#[tokio::test]
async fn seeking_a_new_song_ignores_the_old_length() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 4, 40.0).await;
        r.shop.put(1, 600.0);
        r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
        r.until("第一首", |s| s["dur"] == 600.0 && s["playing"] == true).await;
        *r.shop.slow.lock().unwrap() = ms(200);
        r.p.next().await.unwrap();
        r.p.seek(500.0).await.unwrap();
        r.sounding(2).await;
        sleep(ms(1500)).await;
        // 最後一秒播完就換下一首，每首最多一次
        assert!(r.played() == [2] || r.played().is_empty(), "{k:?} {:?} {:?}", r.played(), r.events());
        assert!(r.state()["index"].as_i64().unwrap() <= 2, "{k:?} {}", r.state());
        r.done().await;
    }).await;
}

/// 剛按暫停，這首就播完停住了：停在下一首，不能自己又播起來。
#[tokio::test]
async fn pausing_at_the_very_end_stays_quiet() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 3, 300.0).await;
        r.fake.faults(|f| f.halt = Some(Halt::End));
        r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
        r.sounding(1).await;
        r.calm().await;
        r.fake.others(Other::Seek(299));
        r.until("快播完", |s| s["pos"] == 299.0).await;
        r.fake.refuse(ms(1500));
        r.p.toggle().await.unwrap();
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Stopped).await);
        r.until("接回", |s| s["index"] == 1).await;
        let end = Instant::now() + ms(1000) + k.lag;
        while Instant::now() < end {
            assert!(r.fake.now().transport == Transport::Stopped && r.state()["playing"] == false, "{k:?} {:?} {:?}", r.fake.now(), r.events());
            sleep(ms(5)).await;
        }
        assert_eq!(r.played(), [1]);
        r.p.toggle().await.unwrap();
        r.sounding(2).await;
        r.p.stop().await;
    }).await;
}

/// 有人切到別的來源又馬上切回來，或播放機裡面的程式重開：清單整份換了編號（新的還會和舊的重複），內容沒變。
/// 佇列不能跟著亂掉，歌照播。
#[tokio::test]
async fn a_renumbered_list_is_still_ours() {
    let all = kinds().into_iter().filter(|k| k.like == Like::Upmpdcli).map(|k| Kind { speed: 1.0, ..k }).collect();
    each(all, |k| async move {
        for (played, inside) in [(0, false), (3, false), (3, true), (12, true)] {
            let r = Kit::new(k, 30, 300.0).await;
            let ids: Vec<i64> = (1..=30).collect();
            r.p.play(ids.clone(), 0, false).await.unwrap();
            r.sounding(1).await;
            for _ in 0..played {
                r.p.next().await.unwrap();
            }
            r.sounding(1 + played).await;
            r.listed(&(1 + played..=30).collect::<Vec<_>>()).await;
            r.calm().await;
            if inside {
                r.fake.renumber();
            } else {
                r.fake.others(Other::Source(1));
                r.fake.others(Other::Source(0));
            }
            sleep(ms(1500) + k.lag * 4).await;
            assert_eq!(r.p.queue(), (ids, played), "{k:?} {:?}", r.events());
            r.sounding(1 + played).await;
            r.listed(&(1 + played..=30).collect::<Vec<_>>()).await;
            assert!(r.state()["playing"] == true, "{k:?} {} {:?}", r.state(), r.events());
            r.p.next().await.unwrap();
            r.sounding(2 + played).await;
            r.done().await;
        }
    }).await;
}

/// 叫它停的還沒送到就切回、又切走：不能在中間弄丟，最後只有另一邊有聲音。
#[tokio::test]
async fn switching_back_and_forth_still_stops_it() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        for paused in [false, true] {
            let r = Kit::new(k, 3, 300.0).await;
            let other = Fake::start(Config { like: k.like, ..Config::default() }).unwrap();
            r.p.far.add(&other.url()).await.unwrap();
            // 隔一秒多才再試一次
            r.p.far.pace(|x| x.lag = ms(1200));
            r.p.play(vec![1, 2, 3], 0, false).await.unwrap();
            r.sounding(1).await;
            r.until("第一首", on(0)).await;
            r.fake.refuse(ms(1400));
            r.p.set_output(Some(device(&other)), None, false).await.unwrap();
            if paused {
                r.p.toggle().await.unwrap();
            }
            assert_eq!(r.fake.now().transport, Transport::Playing, "還沒送到");
            r.p.set_output(Some(device(&r.fake)), None, false).await.unwrap();
            if paused {
                assert!(r.fake.until(Duration::from_secs(5), |n| n.transport == Transport::Stopped).await, "{k:?} 暫停著換回來 {:?}", r.fake.now());
            }
            r.p.set_output(Some(device(&other)), None, false).await.unwrap();
            assert!(r.fake.until(Duration::from_secs(5), |n| n.transport == Transport::Stopped).await, "{k:?} {paused} {:?}", r.fake.now());
            r.p.stop().await;
        }
    }).await;
}

/// 正在播別人插進來的歌時，別人按了暫停：畫面也要說暫停。
#[tokio::test]
async fn a_guest_can_be_paused_by_others() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 2, 300.0).await;
        r.p.play(vec![1], 0, false).await.unwrap();
        r.sounding(1).await;
        r.calm().await;
        r.fake.others(theirs(&r, 0));
        let id = *r.fake.now().ids.last().unwrap();
        r.fake.others(Other::Play(id));
        r.until("別人的", |s| s["far"]["guest"].is_object()).await;
        for on in [false, true, false] {
            r.fake.others(if on { Other::Resume } else { Other::Pause });
            r.until("跟著變", |s| s["playing"] == on && s["far"]["guest"].is_object()).await;
        }
        r.p.toggle().await.unwrap();
        assert!(r.fake.until(LONG, |n| n.transport == Transport::Playing && n.id == Some(id)).await, "{k:?} {:?}", r.fake.now());
        r.done().await;
    }).await;
}

// ---------- 第二次審查 ----------

/// 別人剛在播放機那邊調小，馬上按快速鍵：從它現在的音量加，不是從記得的，不然會突然很大聲。
#[tokio::test]
async fn a_hotkey_starts_from_the_real_volume() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        let r = Kit::with(k, 1, 300.0, |c| c.volume_max = 60).await;
        // 看狀態隔很久，記得的音量是舊的
        r.p.far.pace(|x| (x.tick, x.lag) = (Duration::from_secs(20), ms(400)));
        let other = Fake::start(Config::default()).unwrap();
        r.p.far.add(&other.url()).await.unwrap();
        r.p.set_output(Some(device(&other)), None, false).await.unwrap();
        r.p.set_output(Some(device(&r.fake)), None, false).await.unwrap();
        r.until("連上", |s| s["far"]["link"] == "on").await;
        r.calm().await;
        r.fake.others(Other::Volume(6));
        assert_eq!(r.state()["volume"], 50.0, "還不知道");
        for _ in 0..4 {
            assert!(r.p.nudge_volume(5.0).await);
        }
        assert!(r.fake.until(LONG, |n| n.volume == 18).await, "{k:?} {:?}", r.fake.now());
        r.until("畫面跟上", |s| s["volume"] == 30.0).await;
        assert!(r.fake.calls().iter().filter(|c| c.action == "SetVolume").all(|c| c.args[0].1.parse::<u32>().unwrap() <= 18), "{k:?} 中間也不能大聲");
        // 過了一陣子別人又調小
        r.calm().await;
        r.fake.others(Other::Volume(3));
        r.p.nudge_volume(-5.0).await;
        assert!(r.fake.until(LONG, |n| n.volume == 0).await, "{k:?} {:?}", r.fake.now());
        r.p.stop().await;
    }).await;
}

/// 停著的時候從佇列拿掉的歌，播放機的清單也要拿掉：別人從播放機按播放時不會播到它。
#[tokio::test]
async fn songs_removed_while_stopped_are_gone() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 6, 300.0).await;
        r.p.play(vec![1, 2, 3, 4], 0, false).await.unwrap();
        r.listed(&[1, 2, 3, 4]).await;
        r.sounding(1).await;
        r.calm().await;
        r.fake.others(Other::Stop);
        r.until("停了", |s| s["far"]["why"] == "stopped").await;
        r.p.remove(0).await.unwrap();
        r.p.remove(1).await.unwrap();
        r.listed(&[2, 4]).await;
        r.calm().await;
        assert!(r.fake.now().transport == Transport::Stopped && r.state()["playing"] == false, "拿掉的時候不能出聲");
        r.fake.others(Other::Play(r.fake.now().ids[1]));
        r.until("跟上", on(1)).await;
        assert_eq!(r.p.queue(), (vec![2, 4], 1), "{k:?} {:?}", r.events());
        r.done().await;
    }).await;
}

/// 睡眠定時到了不要待機的：這首播不了也一樣，不能叫它待機。
#[tokio::test]
async fn a_failed_last_song_does_not_switch_it_off() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 2, 300.0).await;
        r.p.far.set_rest(false);
        r.shop.broken.lock().unwrap().insert(1, "找不到這個檔案".into());
        *r.shop.slow.lock().unwrap() = ms(200);
        r.p.play(vec![1, 2], 0, false).await.unwrap();
        r.p.set_sleep(Some(Sleep::Track)).await.unwrap();
        r.until("停了", |s| s["idle"] == true).await;
        r.calm().await;
        assert!(!r.fake.now().standby, "{k:?} {:?}", r.events());
        r.done().await;
    }).await;
}

/// 剛換到最後一首，這時把它拿掉：要停下來，不會畫面說播完了還在響。
#[tokio::test]
async fn the_last_song_is_removed_just_as_it_starts() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        for wait in [0, 60, 120, 180, 240, 300, 360, 420] {
            let r = Kit::new(k, 2, 300.0).await;
            r.p.play(vec![1, 2], 0, false).await.unwrap();
            r.listed(&[1, 2]).await;
            r.sounding(1).await;
            r.calm().await;
            r.fake.others(Other::Seek(299));
            r.until("快播完", |s| s["pos"] == 299.0).await;
            r.fake.faults(|f| f.slow = ms(80));
            r.sounding(2).await;
            sleep(ms(wait)).await;
            if r.state()["index"] == 1 {
                continue;
            }
            r.p.remove(1).await.unwrap();
            r.until("沒有了", |s| s["idle"] == true).await;
            r.calm().await;
            assert!(r.fake.now().transport == Transport::Stopped && r.state()["playing"] == false, "{k:?} {wait} {:?} {} {:?}", r.fake.now(), r.state(), r.events());
            assert_eq!(r.p.queue().0, [1]);
            r.p.stop().await;
        }
    }).await;
}

/// 播放機裡面的程式重開，新的編號和舊的完全不重複：清單還是我們的，畫面不會說被換掉，佇列也不會動。
#[tokio::test]
async fn a_list_with_all_new_numbers_is_not_taken() {
    let all = kinds().into_iter().filter(|k| k.like == Like::Upmpdcli).map(|k| Kind { speed: 1.0, ..k }).collect();
    each(all, |k| async move {
        for left in [12, 3] {
            let r = Kit::new(k, 30, 300.0).await;
            let ids: Vec<i64> = (1..=30).collect();
            let at = 30 - left;
            r.p.play(ids.clone(), 0, false).await.unwrap();
            r.listed(&ids).await;
            r.p.goto(at).await.unwrap();
            r.sounding(at + 1).await;
            r.listed(&(at + 1..=30).collect::<Vec<_>>()).await;
            r.calm().await;
            r.fake.renumber();
            let end = Instant::now() + ms(1500) + k.lag * 4;
            while Instant::now() < end {
                let s = r.state();
                assert!(s["playing"] == true && s["far"]["mine"] == true, "{k:?} {s} {:?}", r.events());
                sleep(ms(5)).await;
            }
            assert_eq!((r.p.queue(), r.list()), ((ids, at), (at + 1..=30).collect()), "{k:?} {:?}", r.events());
            assert_eq!(r.happened("taken") + r.happened("added") + r.happened("removed"), 0, "{k:?} {:?}", r.events());
            r.p.next().await.unwrap();
            r.sounding(at + 2).await;
            r.done().await;
        }
    }).await;
}

/// 回答很慢的播放機：問一次狀態就超過問的間隔，清單還是要補得滿，不然每首之間都會停。
#[tokio::test]
async fn a_slow_player_still_gets_the_whole_list() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        let r = Kit::new(k, 6, 300.0).await;
        r.fake.faults(|f| f.slow = ms(40));
        r.p.play((1..=6).collect(), 0, false).await.unwrap();
        r.sounding(1).await;
        let end = Instant::now() + Duration::from_secs(8);
        while r.list().len() < 6 {
            assert!(Instant::now() < end, "{k:?} {:?} {:?}", r.list(), r.events());
            sleep(ms(5)).await;
        }
        assert_eq!(r.list(), [1, 2, 3, 4, 5, 6]);
        r.done().await;
    }).await;
}

/// 別人剛清掉清單，還沒看到就改了佇列：不能照舊的樣子改，把一首歌塞進別人的清單。
#[tokio::test]
async fn an_edit_right_after_others_clear_adds_nothing() {
    each(Like::ALL.map(|like| Kind { like, lag: ms(0), speed: 1.0 }).to_vec(), |k| async move {
        for _ in 0..4 {
            let r = Kit::new(k, 8, 300.0).await;
            r.p.play((1..=8).collect(), 0, false).await.unwrap();
            r.listed(&(1..=8).collect::<Vec<_>>()).await;
            r.calm().await;
            let n = r.fake.count("Insert");
            r.fake.others(Other::Clear);
            r.p.shift_to(6, 7, 3).await.unwrap();
            r.until("讓出來", |s| s["far"]["mine"] == false).await;
            r.calm().await;
            assert_eq!((r.fake.count("Insert"), r.list()), (n, vec![]), "{k:?} {:?}", r.events());
            assert_eq!(r.p.queue().0.len(), 8);
            r.done().await;
        }
    }).await;
}

/// 停著的時候別人從播放機點了清單後面的一首：前面的要清掉、後面的要補滿。
#[tokio::test]
async fn resuming_from_the_player_refills_the_list() {
    each(kinds(), |k| async move {
        let r = Kit::new(Kind { speed: 1.0, ..k }, 2, 300.0).await;
        r.p.play(vec![1, 2], 0, false).await.unwrap();
        r.p.set_repeat("one").await.unwrap();
        r.listed(&[1; 21]).await;
        r.sounding(1).await;
        r.calm().await;
        r.fake.others(Other::Stop);
        r.until("停了", |s| s["far"]["why"] == "stopped").await;
        r.calm().await;
        let id = r.fake.now().ids[8];
        r.fake.others(Other::Play(id));
        r.until("跟上", on(0)).await;
        let end = Instant::now() + ms(4000) + k.lag * 4;
        while r.fake.now().ids[0] != id || r.list() != [1; 21] {
            assert!(Instant::now() < end, "{k:?} {:?} {:?}", r.fake.now(), r.events());
            sleep(ms(5)).await;
        }
        r.done().await;
    }).await;
}

/// 網頁與全域快速鍵送的是加減多少：從播放機現在的音量算，換了裝置的不理；電腦的照舊。
#[tokio::test]
async fn hotkeys_send_steps() {
    if common::mpv().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let fake = Fake::start(Config::default()).unwrap();
    let r = Rig::new(tmp.path(), None).await.unwrap();
    pace(&r.app.player, &fake, Kind { like: Like::Upmpdcli, lag: ms(0), speed: 1.0 });
    r.app.player.far.pace(|x| x.tick = Duration::from_secs(20));
    r.post("/api/do/volume", r#"{"to": 35}"#).await;
    r.post("/api/do/volume", r#"{"by": 5}"#).await;
    assert_eq!(r.app.player.settings()["volume"], 40.0);
    r.app.player.far.add(&fake.url()).await.unwrap();
    assert_eq!(r.post("/api/do/output", &json!({"device": device(&fake)}).to_string()).await.0, 200);
    until("連上", async || r.app.player.state()["far"]["link"] == "on").await;
    sleep(ms(300)).await;
    fake.others(Other::Volume(8));
    r.post("/api/do/volume", &json!({"by": 5, "on": "auto"}).to_string()).await;
    r.post("/api/do/volume", &json!({"by": 5, "on": device(&fake)}).to_string()).await;
    assert!(fake.until(LONG, |n| n.volume == 13).await, "{:?}", fake.now());
    r.app.press(rondo_core::desk::Key::Volume(-5.0)).await;
    assert!(fake.until(LONG, |n| n.volume == 8).await, "{:?}", fake.now());
    assert_eq!(r.app.player.settings()["volume"], 40.0);
    r.app.player.stop().await;
}
