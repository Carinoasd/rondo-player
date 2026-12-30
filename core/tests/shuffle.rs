//! 用隨機順序的操作一直播，每一步都拿 Rondo 說的和 mpv 實際在做的比對。
//!
//! 平常只跑幾秒；要長時間跑就設 `RONDO_SOAK`（秒），用 `RONDO_SEED` 指定從哪一個亂數開始。
mod common;
use common::make;
use rondo_core::eq::chain;
use rondo_core::loudness::{Around, Level};
use rondo_core::player::{Cut, Host, Player, Shot, Sleep};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

/// 1 到 4 是一般的檔案，5 到 7 是同一個檔案的三段，8 不存在，9 不是音檔，10 很短，11 查不到，12 只有檔頭、沒有聲音。
const ALL: [i64; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];

/// 播放停住 6 秒會重開輸出，24 秒會換掉播放核心；比這更久才算卡住。
const SELF_HEAL: Duration = Duration::from_secs(30);

struct Songs {
    list: HashMap<i64, String>,
    played: Mutex<Vec<(i64, Instant)>>,
    level: AtomicBool,
    /// 設定頁改過的增益
    more: AtomicI64,
}

impl Host for Songs {
    fn lookup(&self, id: i64) -> Result<(String, String), String> {
        self.list.get(&id).cloned().map(|p| (p, "flac".into())).ok_or_else(|| "找不到這首歌".into())
    }
    fn cut(&self, id: i64) -> Result<Option<Cut>, String> {
        Ok(match id { 5 => Some((0.0, Some(6.0))), 6 => Some((6.0, Some(12.0))), 7 => Some((12.0, None)), _ => None })
    }
    fn changed(&self, _: bool) {}
    fn played(&self, id: i64) {
        self.played.lock().unwrap().push((id, Instant::now()));
    }
    fn level(&self, at: Around, _: Option<&Level>) -> Option<Level> {
        // 5 和 6 相同，接著播；7 不同，要重新載入
        let db = -(at.id as f64) - if at.id == 6 { -1.0 } else { 0.0 } - self.more.load(Ordering::SeqCst) as f64;
        self.level.load(Ordering::SeqCst).then(|| Level { db: Some(db), ..Level::default() })
    }
    fn filter(&self, _: &str, _: Option<i64>, level: Option<&mut Level>) -> Option<String> {
        chain(&level.map(|l| l.stage()).into_iter().collect::<Vec<_>>())
    }
    fn album(&self, id: i64) -> Option<i64> {
        Some(if (5..=7).contains(&id) { 2 } else { 1 })
    }
}

fn songs(dir: &Path) -> HashMap<i64, String> {
    let mut list = HashMap::new();
    let file = |n: &str| dir.join(n).to_str().unwrap().to_string();
    for i in 1..=4 {
        make(&dir.join(format!("{i}.flac")), 6.0, i as u32 * 200, &[]);
        list.insert(i, file(&format!("{i}.flac")));
    }
    make(&dir.join("整軌.flac"), 18.0, 300, &[]);
    (5..=7).for_each(|i| drop(list.insert(i, file("整軌.flac"))));
    list.insert(8, file("沒有.flac"));
    std::fs::write(dir.join("壞.flac"), [7u8; 5000]).unwrap();
    list.insert(9, file("壞.flac"));
    make(&dir.join("短.flac"), 0.4, 500, &[]);
    list.insert(10, file("短.flac"));
    let whole = std::fs::read(dir.join("1.flac")).unwrap();
    let mut at = 4;
    while { let last = whole[at] & 128 != 0; at += 4 + usize::from(whole[at + 2]) * 256 + usize::from(whole[at + 3]); !last } {}
    std::fs::write(dir.join("空.flac"), &whole[..at]).unwrap();
    list.insert(12, file("空.flac"));
    list
}

struct Run {
    seed: u64,
    rng: fastrand::Rng,
    p: Arc<Player>,
    songs: Arc<Songs>,
    dir: std::path::PathBuf,
    log: Vec<String>,
    from: Instant,
    /// 使用者要它安靜；之後沒有按播放就不能出聲
    quiet: bool,
    /// 是使用者按了暫停，不是播完了
    asked: bool,
    /// 上次重新開始播一首歌
    jumped: Instant,
    undo: Option<Shot>,
}

impl Run {
    fn note(&mut self, what: String) {
        self.log.push(format!("{:7.2} {what}", self.from.elapsed().as_secs_f64()));
    }

    fn fail(&self, why: &str) -> ! {
        let from = self.log.len().saturating_sub(25);
        panic!("亂數 {}：{why}\n{}\n佇列 {:?}\n狀態 {}", self.seed, self.log[from..].join("\n"), self.p.queue(), self.p.state());
    }

    async fn get(&self, name: &str) -> Value {
        self.p.poke(json!(["get_property", name])).await.unwrap_or(Value::Null)
    }

    /// 做一件事。
    async fn step(&mut self) {
        let (p, n) = (self.p.clone(), self.p.queue().0.len() as i64);
        let any = self.rng.i64(0..n.max(1));
        let some: Vec<i64> = (0..self.rng.usize(1..7)).map(|_| if self.rng.u8(..) < 200 { self.rng.i64(1..=7) } else { ALL[self.rng.usize(..ALL.len())] }).collect();
        let before = p.queue();
        let loud = |me: &mut Self| (me.quiet, me.asked, me.jumped) = (false, false, Instant::now());
        // 很多問題只在剛好換歌時出現
        if self.rng.u8(..) < 60 && p.playing() {
            let _ = p.seek((p.position().1 - self.rng.f64() * 0.4).max(0.0)).await;
            self.note("拖到快結束".into());
            self.jumped = Instant::now(); // 可能馬上又從頭播同一首
            sleep(Duration::from_millis(self.rng.u64(0..500))).await;
        }
        let pick = self.rng.u32(0..112);
        self.note(format!("{pick} {before:?} {}", brief(&p.state())));
        let r = match pick {
            0..8 => { loud(self); self.note(format!("播放 {some:?}")); p.play(some, 0, self.rng.bool()).await }
            8..14 => { loud(self); self.note("下一首".into()); p.next().await }
            14..18 => { loud(self); self.note("上一首".into()); p.prev().await }
            18..22 => { loud(self); self.note(format!("跳到 {any}")); p.goto(any).await }
            22..32 => {
                self.note("暫停".into());
                let r = p.set_playing(false).await;
                (self.quiet, self.asked) = (true, true);
                r
            }
            32..42 => { loud(self); self.note("播放鍵".into()); p.set_playing(true).await }
            42..52 => {
                let dur = p.position().1.max(1.0);
                let t = self.rng.f64() * dur;
                self.note(format!("拖到 {t:.2}"));
                p.seek(t).await
            }
            52..57 => { let next = self.rng.bool(); self.note(format!("加入 {some:?} {next}"));
                if n == 0 { loud(self) }
                p.add(some, next).await }
            57..63 => {
                self.note(format!("移除 {any}"));
                self.undo = Some(p.shot());
                self.jumped = Instant::now();
                p.remove(any).await
            }
            63..67 => { let to = self.rng.i64(0..=n); self.note(format!("移動 {any} 到 {to}"));
                self.jumped = Instant::now(); // 正在播的移到剛播完的前面，那首本來就會再播一次
                match before.0.get(any as usize) { Some(id) => p.shift_to(any, *id, to).await, None => Ok(()) } }
            67..69 => { self.note("打亂".into()); p.shuffle_rest().await }
            69..73 => { let m = ["off", "all", "one"][self.rng.usize(..3)]; self.note(format!("重複 {m}")); self.jumped = Instant::now(); p.set_repeat(m).await }
            73..77 => { self.songs.more.store(self.rng.i64(0..3), Ordering::SeqCst); self.songs.level.store(self.rng.bool(), Ordering::SeqCst);
                self.note("改音量平衡".into()); p.refilter().await }
            77..79 => { self.note("剛分析好".into()); p.relevel().await }
            79..81 => { self.note("換輸出".into()); p.set_output(Some("null".into()), Some(self.rng.bool()), true).await }
            81..86 => {
                let to = [None, Some(Sleep::Track), Some(Sleep::Album), Some(Sleep::At(Instant::now() + Duration::from_millis(700)))][self.rng.usize(..4)];
                self.note(format!("睡眠 {to:?}"));
                p.set_sleep(to).await
            }
            86..89 => { self.note("核心當掉".into()); let _ = p.poke(json!(["quit"])).await; Ok(()) }
            89..93 => {
                self.note("裝置不見又回來".into());
                let _ = p.poke(json!(["set_property", "ao-pcm-file", format!("{}/無/x.wav", self.dir.display())])).await;
                let _ = p.poke(json!(["set_property", "ao", "pcm"])).await;
                sleep(Duration::from_millis(self.rng.u64(0..1500))).await;
                p.poke(json!(["set_property", "ao", "null"])).await.map(drop).or(Ok(()))
            }
            93..95 => { let v = self.rng.f64() * 100.0; self.note(format!("音量 {v:.0}")); p.set_volume(v).await }
            95..98 => match self.undo.take() {
                Some(s) => { self.note(format!("復原 {:?} {}", s.ids, s.index)); loud(self); p.back(&s, true).await }
                None => Ok(()),
            },
            98..104 => {
                if !self.asked { loud(self) }
                self.note(format!("電台補歌 {some:?}"));
                p.extend(some, || true).await.map(drop)
            }
            104..106 => { let id = some[0]; loud(self); self.note(format!("改播電台 {id}")); p.keep_or_play(id).await }
            106..108 => {
                let paused = self.rng.bool();
                loud(self);
                self.note(format!("接手 {some:?} 暫停 {paused}"));
                let r = p.take_over(some, 0, self.rng.f64() * 5.0, paused, "off", false).await;
                (self.quiet, self.asked) = (paused, paused);
                r
            }
            108..110 => { if n == 0 { loud(self) } self.note(format!("插到 {any} {some:?}")); p.add_at(some, any).await }
            _ => { let gone = self.rng.i64(1..=7); self.note(format!("刪掉 {gone}")); self.undo = Some(p.shot()); self.jumped = Instant::now(); p.prune(|i| i != gone).await }
        };
        if let Err(e) = r {
            self.note(format!("→ {e}"));
        }
    }

    /// 說的和實際的一致。剛做完動作時還在變，等一下再看。
    async fn agree(&mut self) {
        let end = Instant::now() + SELF_HEAL;
        loop {
            let Err(why) = self.look().await else { return };
            if Instant::now() > end {
                self.fail(&why);
            }
            sleep(Duration::from_millis(60)).await;
        }
    }

    async fn look(&self) -> Result<(), String> {
        let s = self.p.state();
        let (pause, core, path, af, at, vol) = (self.get("pause").await, self.get("core-idle").await, self.get("path").await, self.get("af").await, self.get("time-pos").await, self.get("volume").await);
        if self.p.state()["index"] != s["index"] || self.p.state()["playing"] != s["playing"] {
            return Err("一直在變".into());
        }
        if core == false && vol.as_f64().is_some_and(|v| (v - s["volume"].as_f64().unwrap()).abs() > 0.01) {
            return Err(format!("音量 {vol}"));
        }
        if s["playing"] == true {
            if self.quiet {
                return Err("暫停之後自己出聲".into());
            }
            let id = s["track"].as_i64().ok_or("沒有歌卻說在播")?;
            let want = self.songs.lookup(id);
            if core != false || want.as_ref().ok().map(|w| w.0.as_str()) != path.as_str() {
                return Err(format!("說在播 {id}，實際是 {path} 閒著 {core} 暫停 {pause}"));
            }
            let cut = self.songs.cut(id)?.unwrap_or((0.0, None));
            let real = at.as_f64().ok_or("沒有位置")?;
            if (real - cut.0 - s["pos"].as_f64().unwrap()).abs() > 0.5 {
                return Err(format!("位置差太多：實際 {real}，從 {}", cut.0));
            }
        } else if core == false {
            return Err(format!("說沒在播，實際在播 {path} {at}"));
        }
        if core == false {
            let f = self.p.filter();
            let has = af.as_array().is_some_and(|a| !a.is_empty());
            let gain = s["level"]["db"].as_f64();
            if has != gain.is_some() || gain.is_some_and(|g| !af.to_string().contains(&format!("{g:.2}dB"))) || f.is_empty() == has {
                return Err(format!("增益不同：{af}，說的是 {f} {}", s["level"]));
            }
            // 設定改過之後，正在播的一定照新的
            let id = s["track"].as_i64().unwrap_or(0);
            let want = self.songs.level(Around { prev: None, id, next: None }, None).and_then(|l| l.gain());
            if want != gain {
                return Err(format!("增益應該是 {want:?}，實際 {gain:?}"));
            }
        }
        Ok(())
    }

    /// 什麼都不做，看它自己播：要一直前進，不跳過、不重複計次。
    async fn watch(&mut self, time: Duration) {
        let end = Instant::now() + time;
        let (mut last, mut moved) = (self.p.state(), Instant::now());
        let from = Instant::now();
        let mut seen = from;
        while Instant::now() < end {
            sleep(Duration::from_millis(15)).await;
            let s = self.p.state();
            if self.quiet && s["playing"] == true {
                self.fail("暫停之後自己出聲");
            }
            if s["playing"] != true || s["pos"] != last["pos"] || s["index"] != last["index"] {
                moved = Instant::now();
            } else if moved.elapsed() > SELF_HEAL {
                self.fail("說在播，位置卻不動");
            }
            if s["index"] != last["index"] {
                self.note(format!("換到 {} {}", s["index"], brief(&s)));
                let (a, b, n) = (last["index"].as_i64().unwrap(), s["index"].as_i64().unwrap(), s["count"].as_i64().unwrap());
                // 只有放不出來的歌可以跳過。很短的那首可能在兩次查看之間就播完，要真的算過一次播放
                let (ids, mut i) = (self.p.queue().0, (a + 1) % n);
                let short = self.songs.played.lock().unwrap().iter().any(|x| x.0 == 10 && x.1 >= seen);
                while i != b && ids.get(i as usize).is_some_and(|x| [8, 9, 11, 12].contains(x) || (short && *x == 10)) {
                    if ids[i as usize] == 10 {
                        eprintln!("亂數 {}：{} 毫秒沒有查看，短的那首已經播完", self.seed, seen.elapsed().as_millis());
                    }
                    i = (i + 1) % n;
                }
                if from.elapsed() > Duration::from_millis(600) && i != b {
                    self.fail("跳過了歌");
                }
            }
            (last, seen) = (s, Instant::now());
        }
        let list = self.songs.played.lock().unwrap().clone();
        for (k, a) in list.iter().enumerate() {
            if let Some(b) = list[..k].iter().rev().find(|b| b.0 == a.0) {
                // 同一次播放只算一次；拖曳進度不是重新播放
                if a.0 != 10 && b.1 > self.jumped && a.1 - b.1 < Duration::from_millis(2500) && self.p.queue().0.iter().filter(|i| **i == a.0).count() < 2 && self.p.state()["repeat"] == "off" {
                    self.fail(&format!("重複計次 {}", a.0));
                }
            }
        }
        // 睡眠定時讓它停下來了
        if self.p.state()["playing"] == false && self.p.state()["error"].is_null() {
            self.quiet = true;
        }
    }
}

fn brief(s: &Value) -> String {
    format!("歌 {} 在播 {} 位置 {}/{} 睡 {} 錯 {} 重複 {}", s["track"], s["playing"], s["pos"], s["dur"], s["sleep"], s["error"], s["repeat"])
}

#[tokio::test]
async fn anything_in_any_order() {
    let Some(mpv) = common::mpv() else { return };
    let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    let (time, first) = (Duration::from_secs(env("RONDO_SOAK").unwrap_or(8)), env("RONDO_SEED").unwrap_or(1));
    let tmp = tempfile::tempdir().unwrap();
    let list = songs(tmp.path());
    let jobs: Vec<_> = (first..first + env("RONDO_JOBS").unwrap_or(6)).map(|seed| {
        let (mpv, list, dir) = (mpv.clone(), list.clone(), tmp.path().to_path_buf());
        tokio::spawn(async move {
            let songs = Arc::new(Songs { list, played: Mutex::default(), level: AtomicBool::new(false), more: AtomicI64::new(0) });
            let p = Player::new(mpv, songs.clone(), Some(&json!({"volume": 40.0})), true);
            p.start().await.unwrap();
            let tick = p.clone();
            let clock = tokio::spawn(async move { loop { sleep(Duration::from_millis(100)).await; tick.doze().await } });
            let mut r = Run { seed, rng: fastrand::Rng::with_seed(seed), p, songs, dir, log: Vec::new(), from: Instant::now(), quiet: true, asked: false, jumped: Instant::now(), undo: None };
            while r.from.elapsed() < time {
                for _ in 0..r.rng.usize(1..4) {
                    r.step().await;
                    let ms = [0, 0, 5, 40, 300][r.rng.usize(..5)];
                    sleep(Duration::from_millis(ms)).await;
                }
                r.agree().await;
                let ms = r.rng.u64(100..2500);
                r.watch(Duration::from_millis(ms)).await;
            }
            clock.abort();
            r.p.stop().await;
        })
    }).collect();
    let mut bad = Vec::new();
    for j in jobs {
        if let Err(e) = j.await {
            bad.push(e);
        }
    }
    assert!(bad.is_empty(), "{} 個亂數出問題", bad.len());
}
