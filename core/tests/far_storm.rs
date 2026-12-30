//! 播到網路播放機：固定種子亂按、亂出毛病，每一步之後看兩邊對不對得上。
//! `SEED=5 ROUNDS=200 cargo test -p rondo-core --test far_storm -- --ignored --nocapture`；失敗會印出種子與做過的事。
use lumin::fake::{wav, Config, Fake, Files, Halt, Like, Now, Other};
use lumin::Transport;
use rondo_core::player::far::{Later, Miss, Song, Source};
use rondo_core::player::{Host, Player, Sleep};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

const SONGS: i64 = 30;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

struct Shop {
    files: Files,
    songs: HashMap<i64, (f64, Vec<u8>)>,
    /// 拿不到的：真的是整個資料夾，還是只有這首
    broken: Mutex<HashMap<i64, bool>>,
    open: AtomicBool,
    awake: AtomicBool,
}

impl Shop {
    fn url(&self, id: i64) -> String {
        self.files.put(&format!("{id}.wav"), "audio/wav", self.songs[&id].1.clone())
    }

    fn off(&self, id: i64, folder: bool) {
        self.broken.lock().unwrap().insert(id, folder);
        self.files.remove(&format!("{id}.wav"));
    }

    fn mend(&self) {
        let all: Vec<i64> = self.broken.lock().unwrap().drain().map(|x| x.0).collect();
        all.iter().for_each(|i| drop(self.url(*i)));
    }
}

fn whose(url: &str) -> Option<i64> {
    url.rsplit('/').next()?.strip_suffix(".wav")?.parse().ok()
}

struct Home {
    shop: Arc<Shop>,
    played: Mutex<Vec<i64>>,
    /// 電腦這邊播的檔案
    dir: Option<std::path::PathBuf>,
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
            match self.broken.lock().unwrap().get(&id) {
                Some(true) => return Err(Miss::Gone("連不到這個資料夾".into())),
                Some(false) => return Err(Miss::Bad("找不到這個檔案".into())),
                None => {}
            }
            let track = lumin::Track { url: self.url(id), mime: "audio/wav".into(), title: format!("曲{id}"), seconds: Some(self.songs[&id].0), ..Default::default() };
            Ok(Song { track, sent: json!({"converted": false}) })
        })
    }
    fn whose(&self, url: &str) -> Option<i64> {
        whose(url)
    }
    fn awake(&self, on: bool) {
        self.awake.store(on, SeqCst);
    }
}

impl Host for Home {
    fn lookup(&self, id: i64) -> Result<(String, String), String> {
        let d = self.dir.as_ref().ok_or("這裡不會用到")?;
        Ok((d.join(format!("{id}.wav")).to_string_lossy().into_owned(), "wav".into()))
    }
    fn changed(&self, _: bool) {}
    fn played(&self, id: i64) {
        self.played.lock().unwrap().push(id);
    }
    fn album(&self, id: i64) -> Option<i64> {
        Some(id / 5)
    }
    fn source(&self) -> Option<Arc<dyn Source>> {
        Some(self.shop.clone())
    }
}

struct Storm {
    p: Arc<Player>,
    fake: Fake,
    home: Arc<Home>,
    log: Vec<String>,
    /// 使用者動過的音量
    turns: usize,
    volume: u32,
    max: u32,
    /// 清單、播放狀態可能被別人改過
    others: bool,
    /// 有拿不到的歌，一陣子內不會再放
    lacked: bool,
    lag: Duration,
    speed: f64,
    rng: fastrand::Rng,
}

/// 清單在出聲；切到別的來源時不算
fn on(n: &Now) -> bool {
    n.source == 0 && matches!(n.transport, Transport::Playing | Transport::Buffering)
}

impl Storm {
    async fn new(seed: u64, like: Like, lag: Duration, speed: f64) -> Self {
        let mut rng = fastrand::Rng::with_seed(seed);
        let max = [100, 40, 1000][rng.usize(..3)];
        let fake = Fake::start(Config { like, lag, speed, keep: false, volume_max: max, ..Config::default() }).unwrap();
        let songs = (1..=SONGS).map(|i| {
            let s = if lag.is_zero() && rng.u8(..3) == 0 { rng.u32(12..40) } else { rng.u32(60..500) } as f64;
            (i, (s, wav(s, 50, 3.0 + i as f64)))
        }).collect();
        let shop = Arc::new(Shop { files: Files::start(Ipv4Addr::LOCALHOST).unwrap(), songs, broken: Mutex::default(), open: AtomicBool::new(false), awake: AtomicBool::new(false) });
        let home = Arc::new(Home { shop, played: Mutex::default(), dir: None });
        let p = Player::new("沒有這個程式".into(), home.clone(), None, true);
        p.far.pace(|x| {
            (x.rate, x.remote, x.search) = (speed, fake.remote(), fake.search());
            if env("SPEED", 0) > 0 {
                // 真的在用的時間整份縮短，比例和一倍速一樣
                let f = 1.0 / speed;
                (x.tick, x.lag, x.grace) = (x.tick.mul_f64(f), x.lag.mul_f64(f), x.grace.mul_f64(f));
                x.back = x.back.map(|b| b.mul_f64(f));
                return;
            }
            (x.tick, x.lag, x.grace, x.wait) = (ms(30), lag * 2 + ms(80), lag * 2 + ms(600), ms(800));
            x.back = [ms(20), ms(50), ms(100), ms(200), ms(300), ms(300)];
        });
        p.far.add(&fake.url()).await.unwrap();
        p.set_output(Some(format!("lumin/{}", fake.udn())), None, false).await.unwrap();
        let volume = fake.now().volume;
        let s = Self { p, fake, home, log: Vec::new(), turns: 0, volume, max, others: false, lacked: false, lag, speed, rng };
        s.wait("連上", ms(3000), |s| (s.p.state()["far"]["link"] != "on").then(|| "還沒".into())).await.unwrap();
        s
    }

    async fn wait(&self, what: &str, most: Duration, f: impl Fn(&Self) -> Option<String>) -> Result<(), String> {
        let (end, late) = (Instant::now() + most, Instant::now() + most + Duration::from_secs(60));
        let looks = || self.fake.count("Time");
        let from = looks();
        // 剛好對上的不算，要維持一陣子
        let mut good = None;
        loop {
            let Some(why) = f(self) else {
                if good.get_or_insert_with(Instant::now).elapsed() >= ms(80) + self.lag * 2 {
                    return Ok(());
                }
                sleep(ms(4)).await;
                continue;
            };
            good = None;
            // 機器太忙時一秒做不了幾件事：看過夠多次狀態還是不對才算錯
            if Instant::now() > end && (looks() - from >= 60 || Instant::now() > late) {
                return Err(format!("{what}：{why}\n狀態 {}\n播放機 {:?}\n清單 {:?}\n佇列 {:?}\n事件 {:?}", self.p.state(), self.fake.now(), self.list(), self.p.queue(), self.p.far.log().iter().rev().take(12).map(|e| (e.kind, e.nth, e.pos)).collect::<Vec<_>>()));
            }
            sleep(ms(4)).await;
        }
    }

    fn list(&self) -> Vec<i64> {
        self.fake.uris().iter().map(|u| whose(u).unwrap_or(0)).collect()
    }

    /// 兩邊對不上的地方。
    fn odd(&self) -> Option<String> {
        let (s, now, (queue, index)) = (self.p.state(), self.fake.now(), self.p.queue());
        let playing = s["playing"] == true;
        if !playing {
            if !on(&now) || whose(&now.uri).is_none() {
                return None;
            }
            // 停著的時候清單不更新，別人按了播放就會是已經拿掉的歌
            if self.others && !queue.contains(&whose(&now.uri).unwrap()) {
                return None;
            }
            // 讓給別人之後的不算
            return (s["far"]["mine"] == true || !self.others).then(|| "說沒有在播，播放機卻有聲音".into());
        }
        if !on(&now) {
            return Some("說在播，播放機沒有聲音".into());
        }
        let id = whose(&now.uri);
        if s["far"]["guest"].is_object() {
            return (id.is_some() && !self.others).then(|| "說在播別人的".into());
        }
        if id != queue.get(index as usize).copied() || id.is_none() {
            return Some(format!("播的是 {id:?}，佇列是第 {index} 首"));
        }
        let gap = (s["pos"].as_f64().unwrap() - now.seconds).abs();
        if gap > self.speed.max(if env("SPEED", 0) > 0 { 0.0 } else { 50.0 }) * (0.3 + self.lag.as_secs_f64()) {
            return Some(format!("位置差 {gap}"));
        }
        let at = now.ids.iter().position(|i| Some(*i) == now.id)?;
        // 一首一下就過去了，清單來不及補
        if s["dur"].as_f64().unwrap() < 60.0 || self.lacked || index as usize >= queue.len() {
            return None;
        }
        let have: Vec<i64> = self.list().into_iter().skip(at + 1).filter(|i| *i > 0).collect();
        let want = self.want(&queue, index as usize, s["repeat"].as_str().unwrap());
        let mut left = have.iter();
        if self.others && want.iter().all(|w| left.any(|h| h == w)) {
            return None; // 多的是別人加的
        }
        (have != want).then(|| format!("清單後面是 {have:?}，要 {want:?}"))
    }

    fn want(&self, q: &[i64], i: usize, repeat: &str) -> Vec<i64> {
        let sleep = self.p.sleep();
        // 看狀態和看佇列之間剛好換歌
        if i + 1 > q.len() {
            return vec![];
        }
        match sleep {
            Some(Sleep::Track) => vec![],
            Some(Sleep::Album) if repeat == "one" => vec![],
            Some(Sleep::Album) => {
                q[i + 1..].iter().copied().take_while(|x| x / 5 == q[i] / 5).collect()
            }
            _ if repeat == "one" => vec![q[i]; 20],
            _ if repeat == "all" => (0..).flat_map(|_| q.iter().copied()).skip(i + 1).take(q.len().max(20)).collect(),
            _ => q[i + 1..].to_vec(),
        }
    }

    /// 最後對播放機說了什麼，問的不算
    fn calls(&self) -> String {
        let ask = ["TransportState", "Id", "Time", "Volume", "Mute", "Details", "Standby", "SourceIndex", "SourceXml"];
        let all: Vec<String> = self.fake.calls().iter().filter(|c| !ask.contains(&&*c.action)).map(|c| format!("{}{:?}", c.action, c.args.iter().filter(|a| a.0 != "Metadata").map(|a| a.1.rsplit('/').next().unwrap_or("")).collect::<Vec<_>>())).collect();
        all[all.len().saturating_sub(env("CALLS", 30) as usize)..].join(" ")
    }

    fn some(&mut self, n: usize) -> Vec<i64> {
        (0..n).map(|_| self.rng.i64(1..=SONGS)).collect()
    }

    /// 按一下。回傳會不會動到正在播的那首。
    async fn press(&mut self) -> bool {
        let (p, r) = (self.p.clone(), self.rng.u32(..1000));
        let (n, index) = { let q = p.queue(); (q.0.len() as i64, q.1) };
        let any = self.rng.i64(0..n.max(1));
        let (what, breaks, done) = match r {
            _ if n == 0 => {
                let (k, i) = (self.rng.usize(1..25), self.rng.i64(0..25));
                let l = self.some(k);
                (format!("播 {l:?} 從 {i}"), true, p.play(l, i, false).await)
            }
            0..60 => {
                let (k, i) = (self.rng.usize(1..25), self.rng.i64(0..25));
                let l = self.some(k);
                (format!("播 {l:?} 從 {i}"), true, p.play(l, i, false).await)
            }
            60..140 => (format!("跳到 {any}"), true, p.goto(any).await),
            140..230 => ("下一首".into(), true, p.next().await),
            230..280 => ("上一首".into(), true, p.prev().await),
            280..420 => ("播放鍵".into(), true, p.toggle().await),
            420..450 => { let b = self.rng.bool(); (format!("播放 {b}"), true, p.set_playing(b).await) }
            450..530 => { let t = self.rng.f64() * p.position().1.max(10.0); (format!("拉到 {t:.0}"), true, p.seek(t).await) }
            530..600 => (format!("移除 {any}"), any == index, p.remove(any).await),
            600..660 => { let to = self.rng.i64(0..=n); let id = p.queue().0[any as usize]; (format!("移動 {any} 到 {to}"), false, p.shift_to(any, id, to).await) }
            660..720 => { let (k, b) = (self.rng.usize(1..5), self.rng.bool()); let l = self.some(k); (format!("加 {l:?} 下一首 {b}"), false, p.add(l, b).await) }
            720..750 => ("隨機後面的".into(), false, p.shuffle_rest().await),
            750..790 => { let m = ["off", "one", "all"][self.rng.usize(..3)]; (format!("重複 {m}"), false, p.set_repeat(m).await) }
            790..810 => ("清空".into(), true, p.clear().await),
            810..850 => {
                let t = [None, Some(Sleep::Track), Some(Sleep::Album), None][self.rng.usize(..4)];
                (format!("睡眠 {t:?}"), false, p.set_sleep(t).await)
            }
            850..890 => {
                let shot = p.shot();
                let l = self.some(3);
                let stay = self.rng.bool();
                let a = if self.rng.bool() { p.play(l, 0, false).await } else { p.clear().await };
                if self.rng.bool() {
                    sleep(ms(self.rng.u64(..200))).await;
                }
                (format!("換掉又復原 {stay} {:?}", (shot.ids.len(), shot.index, shot.pos)), true, a.and(p.back(&shot, stay).await))
            }
            890..930 => {
                let gone: HashSet<i64> = self.some(4).into_iter().collect();
                (format!("掃描少了 {gone:?}"), false, p.prune(|i| !gone.contains(&i)).await)
            }
            _ => {
                let v = self.rng.u32(..101);
                if p.state()["far"]["link"] == "on" {
                    self.turns += 1;
                    self.volume = (f64::from(v) / 100.0 * f64::from(self.max)).round() as u32;
                }
                (format!("音量 {v}"), false, p.set_volume(v.into()).await)
            }
        };
        self.log.push(format!("{what} -> {done:?}"));
        breaks
    }

    /// 播放機或檔案出事，或別人動它。
    async fn trouble(&mut self) {
        let any = |r: &mut fastrand::Rng, l: &[u32]| l.get(r.usize(..l.len().max(1))).copied();
        let now = self.fake.now();
        let what = match self.rng.u32(..22) {
            0..4 => { let t = self.rng.u64(20..700); self.fake.refuse(ms(t)); format!("連不上 {t}") }
            4..6 => { let (t, m) = (self.rng.u64(20..500), self.rng.bool()); self.fake.reboot(ms(t), m); format!("重開 {t}") }
            6 | 7 => { let n = self.rng.u32(1..4); self.fake.faults(|f| f.lost = n); format!("不回答 {n}") }
            8 => { let t = self.rng.u64(10..1000); self.fake.faults(|f| f.slow = ms(t)); format!("每個動作慢 {t}") }
            9..11 => { let h = [None, Some(Halt::End), Some(Halt::Start), Some(Halt::Next), Some(Halt::First), Some(Halt::Blank)][self.rng.usize(..6)]; self.fake.faults(|f| f.halt = h); format!("播完停 {h:?}") }
            11 | 12 => { let i = self.rng.i64(1..=SONGS); self.home.shop.off(i, false); self.lacked = true; format!("少了檔案 {i}") }
            13 => { (1..=SONGS).for_each(|i| self.home.shop.off(i, true)); self.lacked = true; "資料夾斷了".into() }
            14 => { self.home.shop.mend(); "檔案回來".into() }
            _ => {
                self.others = true;
                let o = match self.rng.u32(..12) {
                    0 => Other::Clear,
                    1 | 2 => { let u = if self.rng.bool() { self.home.shop.url(self.rng.i64(1..=SONGS)) } else { self.home.shop.files.put("別人的", "audio/wav", wav(30.0, 50, 9.0)) }; Other::Add { uri: u, didl: String::new() } }
                    3 | 4 => any(&mut self.rng, &now.ids).map_or(Other::Pause, Other::Delete),
                    5 => any(&mut self.rng, &now.ids).map_or(Other::Pause, Other::Play),
                    6 => Other::Resume,
                    7 => Other::Pause,
                    8 => Other::Stop,
                    9 => Other::Seek(self.rng.u32(..100)),
                    10 => Other::Source(self.rng.usize(..3)),
                    _ => Other::Standby(self.rng.bool()),
                };
                let t = format!("別人 {o:?}");
                self.fake.others(o);
                t
            }
        };
        self.log.push(what);
    }

    fn calm(&mut self) {
        self.fake.faults(|f| *f = Default::default());
        self.home.shop.mend();
    }

    /// 一輪。`wild`：出毛病。
    async fn run(&mut self, steps: usize, wild: bool) -> Result<(), String> {
        let most = ms(4000) + self.lag * 4 + if env("SPEED", 0) > 0 { Duration::from_secs(10).div_f64(self.speed) } else { ms(0) };
        for _ in 0..steps {
            let from = self.fake.played().len();
            let mut breaks = false;
            for _ in 0..[1, 1, 1, 2, 3, 5][self.rng.usize(..6)] {
                if wild && self.rng.u8(..3) == 0 {
                    self.trouble().await;
                    breaks = true;
                } else {
                    breaks |= self.press().await;
                }
                if self.rng.bool() {
                    sleep(ms(self.rng.u64(..120))).await;
                }
            }
            if wild {
                if self.rng.u8(..3) > 0 {
                    sleep(ms(self.rng.u64(..600))).await;
                    continue;
                }
                self.calm();
                self.log.push("都好了".into());
                self.wait("毛病都好了之後", most + ms(18000), Self::odd).await?;
            } else {
                self.wait("按完之後", most, Self::odd).await?;
                if !breaks {
                    // 已經從佇列拿掉、還沒輪到刪就換過去的，剛好在這一瞬間換歌的，本來就要馬上離開
                    let queue = self.p.queue().0;
                    let cut: Vec<_> = self.fake.played()[from..].iter().filter(|x| !x.ended && x.seconds > self.speed * (0.1 + self.lag.as_secs_f64()) && whose(&x.uri).is_none_or(|i| queue.contains(&i))).cloned().collect();
                    if !cut.is_empty() {
                        return Err(format!("改佇列卻中斷了正在播的 {cut:?}"));
                    }
                }
                let v = self.fake.now().volume;
                let sent = self.fake.count("SetVolume");
                if v != self.volume && self.rng.bool() {
                    self.wait("音量", most, |s| (s.fake.now().volume != s.volume).then(|| format!("要 {}", s.volume))).await?;
                }
                if sent > self.turns {
                    return Err(format!("音量送了 {sent} 次，只動過 {} 次", self.turns));
                }
            }
            // 沒有在播的時候不會自己出聲
            if self.rng.u8(..3) == 0 && self.p.state()["playing"] == false {
                let (end, mut said) = (Instant::now() + ms(500) + self.lag * 2, 0);
                while Instant::now() < end {
                    let now = self.fake.now();
                    said = if self.p.playing() { said + 1 } else { 0 };
                    let ours = whose(&now.uri).is_some_and(|i| !self.others || self.p.queue().0.contains(&i));
                    // 讓給別人之後，別人要播什麼都可以
                    let mine = !self.others || self.p.state()["far"]["mine"] == true;
                    if on(&now) && ours && mine || said > 30 {
                        return Err(format!("自己出聲了 {now:?} {}", self.p.state()));
                    }
                    sleep(ms(10)).await;
                }
            }
        }
        sleep(ms(200) + self.lag * 2).await;
        self.count(wild)?;
        // 最後一定能再播，也停得下來
        self.calm();
        self.log.push("最後播一首".into());
        self.p.set_sleep(None).await?;
        self.p.play(vec![7, 8, 9], 0, false).await?;
        self.wait("最後", most + ms(4000), |s| s.odd().or((s.p.state()["playing"] != true).then(|| "沒有在播".into()))).await?;
        self.p.stop().await;
        self.wait("關掉", ms(1500), |s| on(&s.fake.now()).then(|| "還在響".into())).await
    }

    /// 播完的每首一次，沒有多算。
    fn count(&self, wild: bool) -> Result<(), String> {
        let (all, told) = (self.fake.played(), self.home.played.lock().unwrap().clone());
        for id in 1..=SONGS {
            let mine: Vec<_> = all.iter().filter(|x| whose(&x.uri) == Some(id)).collect();
            let (ended, n) = (mine.iter().filter(|x| x.ended).count(), told.iter().filter(|x| **x == id).count());
            let cut = mine.len() - ended;
            if n > mine.len() + 1 || !wild && n + cut + 1 < ended {
                return Err(format!("第 {id} 首播了 {} 次、播完 {ended} 次，算了 {n} 次", mine.len()));
            }
        }
        Ok(())
    }
}

fn env(k: &str, or: u64) -> u64 {
    std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(or)
}

/// 播放機的狀態慢多久、時間走多快。`SPEED=10` 是把真的在用的時間整份縮成十分之一，倍速下才有的假警報少很多。
fn pace(seed: u64) -> (Duration, f64) {
    let late = seed % 4 >= 2;
    match env("SPEED", 0) {
        0 => if late { (ms(250), 20.0) } else { (ms(0), 50.0) },
        n => (if late { ms(1000 / n) } else { ms(0) }, n as f64),
    }
}

async fn storms(wild: bool, rounds: u64, steps: usize) {
    let (first, side) = (env("SEED", 1), env("SIDE", 6));
    let mut jobs = tokio::task::JoinSet::new();
    let mut bad = Vec::new();
    let turn = Arc::new(tokio::sync::Semaphore::new(side as usize));
    for seed in first..first + env("ROUNDS", rounds) {
        let turn = turn.clone();
        jobs.spawn(async move {
            let _t = turn.acquire_owned().await;
            let like = Like::ALL[(seed % 2) as usize];
            let (lag, speed) = pace(seed);
            let mut s = Storm::new(seed, like, lag, speed).await;
            let r = s.run(env("STEPS", steps as u64) as usize, wild).await;
            r.map_err(|e| format!("種子 {seed} {like:?} 慢 {lag:?}：{e}\n事件 {:?}\n{}\n{:#?}", s.p.far.log().iter().rev().take(12).map(|e| (e.kind, e.nth, e.pos)).collect::<Vec<_>>(), s.calls(), s.log.iter().rev().take(env("TAIL", 14) as usize).rev().collect::<Vec<_>>()))
        });
    }
    while let Some(r) = jobs.join_next().await {
        if let Err(e) = r.map_err(|e| e.to_string()).and_then(|r| r) {
            eprintln!("==== {e}\n");
            bad.push(e);
        }
    }
    assert!(bad.is_empty(), "{} 個不對", bad.len());
}

#[tokio::test]
#[ignore = "亂按很久，要的時候自己跑"]
async fn pressing_anything() {
    storms(false, 8, 25).await;
}

#[tokio::test]
#[ignore = "亂按很久，要的時候自己跑"]
async fn pressing_anything_while_things_break() {
    storms(true, 8, 40).await;
}

/// 電腦與播放機之間切來切去，中間照樣亂按、播放機連不到：只有一邊有聲音，音量各管各的，次數不多算。
#[tokio::test]
#[ignore = "很久，要的時候自己跑"]
async fn switching_all_the_time() {
    let Some(mpv) = rondo_core::player::find_mpv() else { return };
    let dir = tempfile::tempdir().unwrap();
    (1..=SONGS).for_each(|i| std::fs::write(dir.path().join(format!("{i}.wav")), wav(300.0, 8000, 200.0)).unwrap());
    let first = env("SEED", 1);
    let mut jobs = tokio::task::JoinSet::new();
    let turn = Arc::new(tokio::sync::Semaphore::new(env("SIDE", 6) as usize));
    for seed in first..first + env("ROUNDS", 4) {
        let (mpv, dir, turn) = (mpv.clone(), dir.path().to_path_buf(), turn.clone());
        jobs.spawn(async move {
            let _t = turn.acquire_owned().await;
            let mut rng = fastrand::Rng::with_seed(seed);
            let like = Like::ALL[(seed % 2) as usize];
            let fake = Fake::start(Config { like, keep: false, ..Config::default() }).unwrap();
            let songs = (1..=SONGS).map(|i| (i, (300.0, wav(300.0, 50, 9.0)))).collect();
            let shop = Arc::new(Shop { files: Files::start(Ipv4Addr::LOCALHOST).unwrap(), songs, broken: Mutex::default(), open: AtomicBool::new(false), awake: AtomicBool::new(false) });
            let home = Arc::new(Home { shop, played: Mutex::default(), dir: Some(dir) });
            let p = Player::new(mpv, home.clone(), Some(&json!({"volume": 33.0})), true);
            p.far.pace(|x| {
                (x.remote, x.search) = (fake.remote(), fake.search());
                (x.tick, x.lag, x.grace, x.wait) = (ms(50), ms(120), ms(600), ms(700));
                x.back = [ms(20), ms(50), ms(100), ms(200), ms(300), ms(300)];
            });
            p.start().await.unwrap();
            let far = p.far.add(&fake.url()).await.unwrap();
            p.play((1..=SONGS).collect(), 3, false).await.unwrap();
            let (mut here, mut log, mut seeks) = (33.0, Vec::new(), 0);
            for step in 0..env("STEPS", 40) {
                for _ in 0..rng.u32(1..4) {
                    let on = rondo_core::player::far::is(&p.device());
                    let what = match rng.u32(..14) {
                        0..5 => { let to = if on { "auto".to_string() } else { far.clone() }; format!("切到 {} {:?}", !on, p.set_output(Some(to), None, false).await) }
                        5 | 6 => format!("播放鍵 {:?}", p.toggle().await),
                        7 => format!("下一首 {:?}", p.next().await),
                        8 => { let i = rng.i64(0..SONGS); format!("跳到 {i} {:?}", p.goto(i).await) }
                        9 => { seeks += 1; let t = rng.i64(0..250) as f64; format!("拉到 {t} {:?}", p.seek(t).await) }
                        10 => {
                            let v = rng.u32(..101);
                            if !on {
                                here = f64::from(v);
                            }
                            format!("音量 {v} {:?}", p.set_volume(v.into()).await)
                        }
                        11 => { let t = rng.u64(50..900); fake.refuse(ms(t)); format!("連不上 {t}") }
                        12 => { let t = rng.u64(50..900); fake.faults(|f| f.slow = ms(t)); format!("慢 {t}") }
                        _ => { fake.faults(|f| *f = Default::default()); "好了".into() }
                    };
                    log.push(what);
                    if rng.bool() {
                        sleep(ms(rng.u64(..200))).await;
                    }
                }
                fake.faults(|f| *f = Default::default());
                let (end, mut good) = (Instant::now() + ms(8000), None);
                loop {
                    let s = p.state();
                    let quiet = p.poke(json!(["get_property", "core-idle"])).await.is_ok_and(|v| v == true);
                    let (on, playing, now) = (s["far"].is_object(), s["playing"] == true, fake.now());
                    let song = p.queue().0[p.queue().1 as usize];
                    let bad = if self::on(&now) != (on && playing) {
                        Some("播放機")
                    } else if quiet == (!on && playing) {
                        Some("電腦")
                    } else if on && playing && whose(&now.uri) != Some(song) {
                        Some("哪一首")
                    } else if p.settings()["volume"] != json!(here) {
                        Some("電腦的音量")
                    } else {
                        None
                    };
                    good = if bad.is_none() { good.or(Some(Instant::now())) } else { None };
                    if good.is_some_and(|t| t.elapsed() > ms(300)) {
                        break;
                    }
                    assert!(Instant::now() < end, "種子 {seed} {like:?} 第 {step} 步：{bad:?}\n{s}\n{now:?}\n{:?}\n{:#?}", p.far.log().iter().rev().take(9).map(|e| (e.kind, e.nth, e.pos)).collect::<Vec<_>>(), &log[log.len().saturating_sub(14)..]);
                    sleep(ms(10)).await;
                }
            }
            // 送到一半斷線的音量會不見，所以只看有沒有送過沒按的
            let sent: Vec<u32> = fake.calls().iter().filter(|c| c.action == "SetVolume").filter_map(|c| c.args[0].1.parse().ok()).collect();
            assert!(sent.iter().all(|v| log.iter().any(|l| l.starts_with(&format!("音量 {v} ")))), "{sent:?}");
            let told = home.played.lock().unwrap().len();
            assert!(told <= seeks + 3, "{seed} 算了 {told} 次，只拉過 {seeks} 次");
            p.stop().await;
            sleep(ms(300)).await;
            assert!(!self::on(&fake.now()), "種子 {seed} 關掉還在響 {:?}", &log[log.len().saturating_sub(8)..]);
        });
    }
    let mut bad = 0;
    while let Some(r) = jobs.join_next().await {
        if let Err(e) = r {
            eprintln!("==== {e}");
            bad += 1;
        }
    }
    assert_eq!(bad, 0);
}

/// 整晚沒有人碰，只有網路、播放機、硬碟出事：一定播到最後一首，不倒退，每首最多算一次。
#[tokio::test]
#[ignore = "很久，要的時候自己跑"]
async fn a_night_nobody_touches() {
    let first = env("SEED", 1);
    let mut jobs = tokio::task::JoinSet::new();
    // 同時太多會把機器的連接埠用光，全部連不上
    let turn = Arc::new(tokio::sync::Semaphore::new(env("SIDE", 20) as usize));
    for seed in first..first + env("ROUNDS", 6) {
        let turn = turn.clone();
        jobs.spawn(async move {
            let _t = turn.acquire_owned().await;
            let like = Like::ALL[(seed % 2) as usize];
            let (lag, speed) = pace(seed);
            let mut s = Storm::new(seed, like, lag, speed).await;
            let n = env("LONG", 200) as i64;
            s.p.play((0..n).map(|i| i % SONGS + 1).collect(), 0, false).await.unwrap();
            let (mut index, mut cured, mut many) = (0, None, 0);
            let mut moved = Instant::now();
            loop {
                let now = s.p.state();
                let i = now["index"].as_i64().unwrap();
                assert!(i >= index, "{seed} 倒退 {index} → {i}：{:?}", s.p.far.log().iter().rev().take(9).collect::<Vec<_>>());
                if i > index {
                    (index, moved) = (i, Instant::now());
                }
                if now["idle"] == true && i == n - 1 {
                    break;
                }
                let tail = || format!("{seed} {like:?} 停在 {i}：{now}\n{:?}\n{:?}\n{:?}", s.fake.now(), s.p.far.log().iter().rev().take(12).map(|e| (e.kind, e.nth, e.pos)).collect::<Vec<_>>(), &s.log[s.log.len().saturating_sub(12)..]);
                assert!(now["playing"] == true, "自己停下來了 {}", tail());
                assert!(moved.elapsed() < Duration::from_secs(90), "不動了 {}", tail());
                if cured.is_some_and(|t| Instant::now() > t) {
                    s.calm();
                    cured = None;
                } else if cured.is_none() && s.rng.u32(..900) == 0 {
                    many += 1;
                    let t = s.rng.u64(100..1500);
                    let what = s.rng.u32(..8);
                    s.log.push(format!("{what} {t} 在 {i} {:.2}", std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs_f64() % 10000.0));
                    match what {
                        0 | 1 => s.fake.refuse(ms(t)),
                        2 => s.fake.reboot(ms(t / 3), s.rng.bool()),
                        3 => s.fake.faults(|f| f.lost = 2),
                        4 => s.fake.faults(|f| f.slow = ms(t)),
                        5 => { let h = [Halt::End, Halt::Start, Halt::Next, Halt::First, Halt::Blank][s.rng.usize(..5)]; s.fake.faults(|f| f.halt = Some(h)) }
                        6 => (1..=SONGS).for_each(|i| s.home.shop.off(i, true)),
                        // 連線、檔案一起斷
                        _ => { s.fake.refuse(ms(t)); (1..=SONGS).for_each(|i| s.home.shop.off(i, true)); }
                    }
                    cured = Some(Instant::now() + ms(t));
                }
                sleep(ms(5)).await;
            }
            sleep(ms(300)).await;
            let (told, log) = (s.home.played.lock().unwrap().len(), s.p.far.log());
            let count = |k: &str| log.iter().filter(|e| e.kind == k).count();
            if env("EVENTS", 0) > 0 {
                eprintln!("{seed} {:#?}\n{:?}", s.log, log.iter().map(|e| format!("{:.2} {} {} {} {}", e.at % 10000.0, e.kind, e.nth, e.pos, e.n)).collect::<Vec<_>>());
            }
            eprintln!("種子 {seed} {like:?}：{n} 首算了 {told} 次，出事 {many} 次；斷線 {} 重開 {} 自己接 {} 資料夾 {} 播不了 {}", count("lost"), count("reboot"), count("kick"), count("folder"), count("failed"));
            assert!(told as i64 <= n && told as i64 >= n - 3 - many, "{seed} {told}");
            assert_eq!(s.fake.count("SetVolume"), 0);
        });
    }
    let mut bad = 0;
    while let Some(r) = jobs.join_next().await {
        if let Err(e) = r {
            eprintln!("==== {e}");
            bad += 1;
        }
    }
    assert_eq!(bad, 0);
}
