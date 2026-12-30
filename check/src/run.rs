//! 檢查的流程。
//!
//! 測試音加在播放機清單的最後面，不清掉原本的：萬一中途斷線或當掉，使用的人的清單還在，
//! 只是後面多了幾首，下次打開會先拿掉。結束或中途停止都走 [`Cx::tidy`] 還原。

use crate::feed::{Body, Feed, Hit, Trick, COVER, MARK};
use crate::look::{self, Smb, Trouble};
use crate::page::{Song, Ui};
use crate::report::Report;
use crate::t;
use crate::text::{same, sec, yes, T};
use crate::tone::{self, Pcm};
use lumin::http::Url;
use lumin::remote::{self, Key};
use lumin::ssdp::{self, Search};
use lumin::{Details, Device, Entry, Error, Player, Result, Status, Track, Transport};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 測試時才要改的
#[derive(Clone)]
pub struct Config {
    pub search: Search,
    /// 直接用這些描述檔找音樂伺服器，不用搜尋
    pub servers: Vec<Url>,
    /// UDP 指令的埠、SMB 的埠
    pub remote: u16,
    pub smb: u16,
    /// 模擬機的時間走多快，等的時間跟著縮
    pub speed: f64,
}

impl Default for Config {
    fn default() -> Self {
        Config { search: Search::default(), servers: Vec::new(), remote: remote::PORT, smb: 445, speed: 1.0 }
    }
}

pub fn steps() -> Vec<T> {
    vec![
        t!("說明", "About"),
        t!("找 U2", "Find the U2"),
        t!("連續播", "Play in a row"),
        t!("聽交界", "Listen for gaps"),
        t!("控制", "Controls"),
        t!("怎麼拿檔", "How it fetches"),
        t!("其他格式", "Other formats"),
        t!("L2", "L2"),
        t!("音量", "Volume"),
        t!("待機", "Standby"),
        t!("你的歌", "Your songs"),
        t!("還原與報告", "Restore & report"),
    ]
}

/// 副檔名收哪些，與可以怎麼稱呼；播放機列了哪一個就用哪一個
pub fn mimes(ext: &str) -> &'static [&'static str] {
    match ext {
        "flac" => &["audio/flac", "audio/x-flac"],
        "wav" => &["audio/wav", "audio/x-wav", "audio/wave"],
        "aif" | "aiff" => &["audio/aiff", "audio/x-aiff"],
        "mp3" => &["audio/mpeg", "audio/mp3"],
        "m4a" => &["audio/mp4", "audio/x-m4a", "audio/m4a", "audio/alac"],
        "aac" => &["audio/aac", "audio/x-aac"],
        "dsf" => &["audio/x-dsf", "audio/dsf", "audio/x-dsd", "audio/dsd"],
        "dff" => &["audio/x-dff", "audio/dff", "audio/x-dsd", "audio/dsd"],
        "ogg" => &["audio/ogg", "application/ogg"],
        "opus" => &["audio/opus", "audio/ogg"],
        _ => &[],
    }
}

/// 開始前記下來的，結束時照它還原
struct Before {
    list: Vec<Entry>,
    /// 停在、播到第幾首（從 1 算）
    at: Option<usize>,
    playing: bool,
    source: Option<u32>,
    repeat: bool,
    shuffle: bool,
    standby: bool,
    volume: Option<u32>,
}

/// 我們動過、要還原的
#[derive(Default)]
struct Touched {
    list: bool,
    source: bool,
    repeat: bool,
    shuffle: bool,
    /// 原本的音量，與我們調成的
    volume: Option<(u32, u32)>,
    standby: bool,
}

/// 一首測試音
#[derive(Clone)]
struct Clip {
    name: String,
    /// 報告裡叫它什麼
    label: String,
    mime: String,
    seconds: f64,
    rate: u32,
    bits: u32,
    body: Body,
    trick: Trick,
}

/// 一段連續播的結果
#[derive(Default)]
struct Run {
    /// 每一首第一次看到是什麼時候
    starts: Vec<Option<Instant>>,
    /// 最後停下來的時候
    end: Option<Instant>,
    /// 播完第幾首（從 0 算）之後自己停住，要我們推一把
    halts: Vec<usize>,
    /// 停下來那一刻的狀態
    last: Option<Status>,
    reached: Vec<u32>,
    details: Vec<Option<Details>>,
    /// 問一次要多久，也就是上面的時間有多準
    step: f64,
    started: bool,
}

pub struct Cx {
    ui: Ui,
    cfg: Config,
    pub report: Report,
    player: Option<Player>,
    feed: Option<Feed>,
    before: Option<Before>,
    touched: Touched,
    /// 現在清單裡是我們的
    mine: Vec<u32>,
    formats: Vec<String>,
    /// 音樂伺服器上的歌
    remote: Vec<Track>,
    /// 正在放、還沒有回答的：網址與放之前清單裡的編號。這時停掉，它可能已經放進去了
    half: Option<(String, Vec<u32>)>,
}

/// 整個跑一次。按了停止就收拾好再回來；報告放在網頁上
pub async fn run(ui: Ui, cfg: Config) {
    let mut cx = Cx {
        ui: ui.clone(),
        cfg,
        report: Report::default(),
        player: None,
        feed: None,
        before: None,
        touched: Touched::default(),
        mine: Vec::new(),
        formats: Vec::new(),
        remote: Vec::new(),
        half: None,
    };
    for k in ["USER", "USERNAME", "LOGNAME", "HOSTNAME", "COMPUTERNAME"] {
        cx.report.secret(&std::env::var(k).unwrap_or_default());
    }
    let whole = tokio::select! {
        r = cx.flow() => Some(r),
        () = ui.stopped() => None,
    };
    ui.clear();
    if whole.is_none() && cx.player.is_none() && cx.before.is_none() {
        // 還沒開始就停
        cx.report.head(t!("結果", "Result"));
    }
    let done = matches!(whole, Some(Ok(())));
    match whole {
        None => cx.report.note(t!("提早停止", "Stopped early"), t!("是", "yes")),
        Some(Err(e)) => cx.report.note(t!("沒有做完", "Not finished"), wrong(&e)),
        Some(Ok(())) => {}
    }
    cx.report.data("finished", done);
    ui.step(steps().len() - 1);
    cx.tidy().await;
    if let Some(f) = &cx.feed {
        cx.report.data("cover", covers(&f.all()));
    }
    ui.finish([cx.report.render(0), cx.report.render(1)]);
}

/// 錯誤：只說哪一種，不帶播放機說的話以外的東西
fn wrong(e: &Error) -> T {
    let en = match e {
        Error::Timeout => "timed out".to_owned(),
        Error::Net(k) => format!("connection problem: {k}"),
        Error::Http(s) => format!("HTTP {s}"),
        Error::Upnp { code, text } => format!("error {code} {text}"),
        Error::Bad(_) => "answer not understood".into(),
        Error::TooBig => "answer too big".into(),
        Error::Missing(w) => format!("no {w} service"),
    };
    [e.to_string(), en]
}

fn covers(all: &[Hit]) -> Value {
    let mine = all.iter().filter(|h| h.name == COVER);
    json!({"player": mine.clone().filter(|h| h.player).count(), "others": mine.filter(|h| !h.player).count()})
}

/// 只由牌子、型號這種字組成的名字，不是自己取的
fn plain(name: &str, known: &[&str]) -> bool {
    let words = |s: &str| -> Vec<String> { s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_owned).collect() };
    let mut ok: Vec<String> = known.iter().flat_map(|k| words(k)).collect();
    ok.extend(["lumin", "u1", "u2", "u2x", "l1", "l2", "mini", "upnp", "server", "media", "music", "library", "renderer", "upmpdcli", "ohpipeline"].map(str::to_owned));
    words(name).iter().all(|w| ok.contains(w))
}

impl Cx {
    async fn sleep(&self, seconds: f64) {
        tokio::time::sleep(Duration::from_secs_f64(seconds / self.cfg.speed)).await;
    }

    /// 過了多久，照播放機的時間
    fn since(&self, t: Instant) -> f64 {
        self.between(t, Instant::now())
    }

    fn between(&self, a: Instant, b: Instant) -> f64 {
        b.saturating_duration_since(a).as_secs_f64() * self.cfg.speed
    }

    fn player(&self) -> Result<Player> {
        self.player.clone().ok_or(Error::Missing("Playlist"))
    }

    fn feed(&self) -> Result<&Feed> {
        self.feed.as_ref().ok_or(Error::Net(std::io::ErrorKind::AddrNotAvailable))
    }

    // ---------- 流程 ----------

    async fn flow(&mut self) -> Result<()> {
        self.ui.step(0);
        self.ui.say(t!(
            "這個小工具會請你的 LUMIN U2 放幾段很小聲的測試音，問你幾個「聽得到嗎」的問題，大約 10 分鐘。\n\
             ・不會自己動音量。要試音量時會先問你，而且只往小調一下再調回來。\n\
             ・你原本的清單不會清掉：測試音加在最後面，做完就拿掉。正在播的音樂會停下來。\n\
             ・隨時可以按下面的「停止並還原」。\n\
             ・不會上傳任何東西。最後給你看一份報告，要不要給別人看由你決定。\n\
             先把 U2 和後面的音響打開，音量放在平常偏小的位置。",
            "This tool asks your LUMIN U2 to play a few quiet test tones and asks you what you hear. It takes about 10 minutes.\n\
             ・It never changes the volume by itself. It asks first, and only turns it down briefly and back.\n\
             ・Your queue is not cleared: test tones go at the end and are removed afterwards. Music that is playing will stop.\n\
             ・You can press “Stop and restore” at any time.\n\
             ・Nothing is uploaded. At the end you see a report and decide whether to share it.\n\
             Please turn on the U2 and your amplifier, and set the volume a little lower than usual."
        ));
        self.ui.ask("start", t!("準備好了嗎？", "Ready?"), &[("go", t!("開始", "Start"))]).await;
        self.ui.step(1);
        self.find().await?;
        self.facts().await?;
        self.snapshot().await?;
        let go = self.agree().await;
        if go {
            for (i, name) in [(2, "row"), (3, "join"), (4, "control"), (5, "fetch"), (6, "formats")] {
                self.ui.step(i);
                let r = match i {
                    2 => self.row().await,
                    3 => self.join().await,
                    4 => self.control().await,
                    5 => self.fetch().await,
                    _ => self.formats_too().await,
                };
                self.section(name, r).await?;
                // 播放機連不到我們的檔案，後面幾步都不用試了
                if i == 2 && !self.reached() {
                    break;
                }
            }
        }
        self.ui.step(7);
        let r = self.l2(go).await;
        self.section("l2", r).await?;
        self.ui.step(8);
        let r = self.volume(go).await;
        self.section("volume", r).await?;
        self.ui.step(9);
        let r = self.standby(go).await;
        self.section("standby", r).await?;
        if go && self.reached() {
            self.ui.step(10);
            let r = self.yours().await;
            self.section("yours", r).await?;
        }
        Ok(())
    }

    /// 一段出了錯：記下來，還連得到就做下一段
    async fn section(&mut self, name: &'static str, r: Result<()>) -> Result<()> {
        if let Err(e) = r {
            self.report.note(t!("這一段沒做完", "This part did not finish"), wrong(&e));
            self.report.push("errors", json!([name, wrong(&e)[1]]));
            if e.lost() {
                let p = self.player()?;
                self.ui.say(t!("U2 突然連不到了，等它回來……", "The U2 stopped answering. Waiting for it…"));
                let t = Instant::now();
                while p.transport().await.is_err_and(|e| e.lost()) {
                    if t.elapsed() > Duration::from_secs(40) {
                        return Err(e);
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                self.report.data(&format!("back_after_{name}"), t.elapsed().as_secs());
            }
        }
        let _ = self.remove_mine().await;
        Ok(())
    }

    // ---------- 找到它 ----------

    async fn find(&mut self) -> Result<()> {
        self.report.head(t!("播放機", "Player"));
        self.report.data("system", look::system());
        self.report.note(t!("這台電腦", "This computer"), same(look::system()));
        let mut tries = 0;
        let device = loop {
            tries += 1;
            self.ui.say(t!("正在找 U2……", "Looking for the U2…"));
            let mut all = ssdp::find(&self.cfg.search).await;
            all.sort_by_key(|d| !d.lumin());
            if !all.is_empty() {
                self.report.data("found_after_tries", tries);
                self.report.data("players_found", all.len());
                break match self.pick(all).await {
                    Some(d) => d,
                    None => continue,
                };
            }
            let why = look::trouble().await;
            self.report.data("search_trouble", why.name()[1].clone());
            if let Some(d) = self.lost(why).await {
                self.report.data("found_by", "address");
                break d;
            }
        };
        let p = Player { remote: self.cfg.remote, ..Player::new(device) };
        self.feed = match Feed::start(p.device.local, p.device.ip).await {
            Ok(f) => Some(f),
            Err(e) => {
                self.report.data("feed_error", e.kind().to_string());
                None
            }
        };
        if let Some(f) = &self.feed {
            f.put(COVER, "image/jpeg", Body::Bytes(Arc::new(include_bytes!("../web/cover.jpg").to_vec())), Trick::default());
        }
        self.player = Some(p);
        Ok(())
    }

    /// 只有一台 LUMIN 就是它；不然請使用的人選
    async fn pick(&mut self, all: Vec<Device>) -> Option<Device> {
        if all.len() == 1 && all[0].lumin() {
            return all.into_iter().next();
        }
        let mut buttons: Vec<(String, T)> = all.iter().enumerate().map(|(i, d)| (i.to_string(), same(format!("{}（{} {}）", d.name, d.maker, d.model)))).collect();
        buttons.push(("again".into(), t!("都不是，再找一次", "None of these, search again")));
        let said = self.ui.choose("which", t!("要檢查哪一台？", "Which one should be checked?"), buttons).await;
        all.into_iter().nth(said.parse().ok()?)
    }

    /// 找不到：說可能的原因，讓他再試或輸入位址
    async fn lost(&mut self, why: Trouble) -> Option<Device> {
        self.ui.say(match why {
            Trouble::Offline => t!("這台電腦好像沒有連上家裡的網路。請連上和 U2 同一個 Wi‑Fi 或網路線，再按「再找一次」。", "This computer does not seem to be on your home network. Join the same Wi‑Fi or wired network as the U2, then search again."),
            Trouble::Blocked => t!(
                "Mac 不讓這個工具連到家裡的網路。\n\
                 ・如果剛剛跳出「想要尋找並連接區域網路上的裝置」，請按「允許」，再按「再找一次」。\n\
                 ・沒看到或按錯了：按「打開設定」，在「隱私權與安全性 → 區域網路」把「終端機」（或這個工具）的開關打開，再按「再找一次」。\n\
                 ・已經是開的還是不行：關掉再打開一次；最後的辦法是重新開機。",
                "The Mac is not letting this tool reach your home network.\n\
                 ・If a window asked to “find and connect to devices on your local network”, choose Allow, then search again.\n\
                 ・If you missed it: press “Open Settings”, go to Privacy & Security → Local Network, turn on Terminal (or this tool), then search again.\n\
                 ・If it is already on: turn it off and on again; as a last resort, restart the Mac."
            ),
            Trouble::Silent => t!(
                "找不到 U2。請看看：\n\
                 ・U2 有沒有打開、LUMIN 的 App 找不找得到它。\n\
                 ・電腦和 U2 是不是接在同一個分享器（訪客 Wi‑Fi 不行）。\n\
                 ・電腦如果開著 VPN，請先關掉。\n\
                 也可以在 LUMIN App 的設定裡看 U2 的 IP 位址，打在下面。",
                "The U2 was not found. Please check:\n\
                 ・Is the U2 on, and can the LUMIN app find it?\n\
                 ・Are the computer and the U2 on the same router (not guest Wi‑Fi)?\n\
                 ・If a VPN is on, turn it off.\n\
                 You can also look up the U2's IP address in the LUMIN app settings and type it below."
            ),
        });
        let mut buttons = vec![("again", t!("再找一次", "Search again")), ("address", t!("用這個位址找", "Use this address"))];
        if why == Trouble::Blocked {
            buttons.push(("settings", t!("打開設定", "Open Settings")));
        }
        let (said, text) = self.ui.write("lost", t!("要怎麼做？", "What next?"), &buttons).await;
        match said.as_str() {
            "settings" => look::settings(),
            "address" if !text.trim().is_empty() => {
                self.ui.say(t!("正在找……", "Looking…"));
                return ssdp::at(&text, &self.cfg.search).await.ok();
            }
            _ => {}
        }
        None
    }

    /// 只讀的：描述檔、服務、格式
    async fn facts(&mut self) -> Result<()> {
        self.ui.say(t!("找到了，正在看它的資料……", "Found it. Reading its details…"));
        let p = self.player()?;
        let d = p.device.clone();
        let paper = look::paper(&d.location).await.unwrap_or_default();
        let plain = plain(&d.name, &[&d.maker, &d.model]);
        for s in paper.secret.iter().chain([&d.udn, &d.name]) {
            if !(plain && *s == d.name) {
                self.report.secret(s);
            }
        }
        for ip in [d.ip, d.local] {
            self.report.secret(&ip.to_string());
        }
        self.report.note(t!("名稱", "Name"), if plain { same(&d.name) } else { t!("自己取的名字（不寫出來）", "a custom name (not shown)") });
        self.report.note(t!("牌子、型號", "Make and model"), same(format!("{} {} {}", d.maker, d.model, d.model_number)));
        self.report.note(t!("說明欄", "Description"), same(&paper.about));
        self.report.note(t!("網路程式", "Network software"), same(&paper.server));
        // 韌體寫在哪一欄各家不同，所以 Product 說的全部留著
        for (key, action) in [("model", "Model"), ("product", "Product"), ("maker", "Manufacturer")] {
            if let Ok(a) = p.call("Product", action, &[]).await {
                let v: Vec<String> = ["Name", "Info"].iter().filter_map(|k| a.text(k).ok()).map(str::to_owned).collect();
                // 房間與自己取的名字只在 Product 這個動作裡
                if key == "product" {
                    for k in ["Room", "Name"] {
                        let s = a.text(k).unwrap_or_default();
                        if !crate::run::plain(s, &[&d.maker, &d.model]) {
                            self.report.secret(s);
                        }
                    }
                }
                self.report.data(&format!("product_{key}"), v);
            }
        }
        let services: Vec<String> = d.services.iter().map(|s| s.kind.rsplit(':').take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(":")).collect();
        self.report.note(t!("服務", "Services"), same(services.join(" ")));
        self.report.data("services", d.services.iter().map(|s| s.kind.clone()).collect::<Vec<_>>());
        self.report.data("server", paper.server.clone());
        self.report.data("model_number", paper.number.clone());
        self.report.data("is_lumin", d.lumin());
        let net = look::together(d.local, d.ip);
        self.report.data("same_network", net);
        self.report.note(
            t!("和電腦同一段網路", "Same network as this computer"),
            net.map_or(t!("看不出來", "unknown"), |b| if b { t!("是", "yes") } else { t!("不是", "no") }),
        );
        let t = Instant::now();
        let max = p.tracks_max().await;
        self.report.data("one_question_ms", t.elapsed().as_millis() as u64);
        if let Ok(n) = max {
            self.report.note(t!("清單最多幾首", "Queue limit"), same(n));
            self.report.data("tracks_max", n);
        }
        match p.formats().await {
            Ok(f) => {
                self.report.note(t!("說收得下的格式", "Formats it lists"), if f.is_empty() { t!("沒有寫", "none") } else { same(f.join(" ")) });
                self.report.data("formats", f.clone());
                self.formats = f;
            }
            Err(e) => self.report.note(t!("格式清單問不到", "No format list"), wrong(&e)),
        }
        if let Ok(all) = p.sources().await {
            // 名字可以自己改，只留種類
            self.report.data("sources", all.iter().map(|s| s.kind.clone()).collect::<Vec<_>>());
        }
        Ok(())
    }

    /// 記下現在的樣子；上次沒收拾完的先拿掉
    async fn snapshot(&mut self) -> Result<()> {
        let p = self.player()?;
        let standby = p.standby().await.unwrap_or(false);
        self.report.data("standby_at_start", standby);
        if standby {
            self.ui
                .ask("wake", t!("U2 正在待機。可以叫醒它嗎？做完會讓它回去待機。", "The U2 is in standby. May I wake it? It goes back to standby afterwards."), &[("yes", t!("可以", "Yes"))])
                .await;
            self.touched.standby = true;
            let t = Instant::now();
            let r = p.power(true).await;
            let took = json!(round(self.since(t)));
            self.report.data("wake_at_start_s", r.map_or_else(|e| json!(wrong(&e)[1]), |()| took));
        }
        let left = self.sweep().await?;
        self.report.data("mine_left_from_before", left);
        let (_, ids) = p.ids().await?;
        let list = self.entries(&ids).await?;
        let now = p.status().await?;
        let at = now.id.and_then(|id| ids.iter().position(|i| *i == id)).map(|i| i + 1);
        self.before = Some(Before {
            list,
            at,
            playing: now.transport != Transport::Stopped,
            source: p.source().await.ok(),
            repeat: p.repeat().await.unwrap_or(false),
            shuffle: p.shuffle().await.unwrap_or(false),
            standby,
            volume: p.volume().await.ok(),
        });
        self.report.data("songs_in_queue", ids.len());
        Ok(())
    }

    /// 清單裡每一首的內容，照順序。少了任何一首就是錯誤：沒有記全就不動它
    async fn entries(&self, ids: &[u32]) -> Result<Vec<Entry>> {
        let p = self.player()?;
        let mut all = Vec::with_capacity(ids.len());
        for some in ids.chunks(100) {
            let mut got = p.read_list(some).await?;
            for id in some {
                match got.iter().position(|e| e.id == *id) {
                    Some(i) => all.push(got.swap_remove(i)),
                    None => all.push(p.read(*id).await?),
                }
            }
        }
        Ok(all)
    }

    async fn agree(&mut self) -> bool {
        let Some(b) = &self.before else { return false };
        let (n, max) = (b.list.len(), self.report_max());
        let state = if b.playing { t!("現在有音樂在播，會停下來。", "Music is playing now and will stop.") } else { T::default() };
        if self.feed.is_none() || max.is_some_and(|m| n + 12 > m as usize) {
            self.report.note(t!("播放的測試", "Playback tests"), t!("清單太滿或開不了檔案服務，略過", "skipped: queue too full or file server unavailable"));
            return false;
        }
        let [zh, en] = state;
        let text = t!(
            "U2 的清單裡現在有 {n} 首。測試音會加在最後面，做完拿掉。{zh}可以開始放了嗎？",
            "The U2's queue has {n} songs now. Test tones go at the end and are removed afterwards. {en} May I start playing?"
        );
        self.ui.say(t!("記下原本的樣子了。", "Noted how everything was."));
        let said = self.ui.ask("play", text, &[("yes", t!("可以", "Yes")), ("no", t!("不要放，其他的照做", "Don't play, do the rest"))]).await;
        if said != "yes" {
            self.report.note(t!("播放的測試", "Playback tests"), t!("選擇不放", "declined"));
            return false;
        }
        let r = self.prepare().await;
        if let Err(e) = &r {
            self.report.note(t!("切不到清單", "Could not switch to the queue"), wrong(e));
        }
        r.is_ok()
    }

    fn report_max(&self) -> Option<u32> {
        self.report.get("tracks_max").and_then(Value::as_u64).map(|n| n as u32)
    }

    /// 切到清單、關掉隨機與重複
    async fn prepare(&mut self) -> Result<()> {
        let p = self.player()?;
        self.touched.list = true;
        // 先記再動：送到一半被停掉也會還原
        self.touched.source = p.has("Product") && !p.on_playlist().await?;
        self.report.data("was_on_other_source", self.touched.source);
        if self.touched.source {
            p.use_playlist().await?;
            self.sleep(1.5).await;
            // upmpdcli 切回清單會自己接著播，下面的 quiet 會停掉
        }
        self.quiet().await?;
        if self.touched.source {
            // 編號可能全部換過
            let ids = p.ids().await?.1;
            if let Some(b) = self.before.as_mut().filter(|b| b.list.len() == ids.len()) {
                b.list.iter_mut().zip(ids).for_each(|(e, id)| e.id = id);
            }
        }
        let b = self.before.as_ref();
        let (repeat, shuffle) = b.map_or((false, false), |b| (b.repeat, b.shuffle));
        if repeat {
            self.touched.repeat = true;
            p.set_repeat(false).await?;
        }
        if shuffle {
            self.touched.shuffle = true;
            p.set_shuffle(false).await?;
        }
        Ok(())
    }

    // ---------- 放東西 ----------

    /// 停下來，等到它真的說停了
    async fn quiet(&self) -> Result<()> {
        let p = self.player()?;
        if p.transport().await? != Transport::Stopped {
            p.stop().await?;
        }
        self.until(4.0, |s| s.transport == Transport::Stopped).await?;
        Ok(())
    }

    /// 等到 `f` 成立，回傳過了幾秒
    async fn until(&self, seconds: f64, f: impl Fn(&Status) -> bool) -> Result<Option<f64>> {
        let p = self.player()?;
        let t = Instant::now();
        loop {
            let s = p.status().await?;
            if f(&s) {
                return Ok(Some(self.since(t)));
            }
            if self.since(t) > seconds {
                return Ok(None);
            }
            self.sleep(0.05).await;
        }
    }

    /// 放進清單的最後面
    async fn add(&mut self, clips: &[Clip]) -> Result<Vec<u32>> {
        let mut out = Vec::new();
        for c in clips {
            let url = self.feed()?.put(&c.name, &c.mime, c.body.clone(), c.trick);
            out.push(self.insert(self.track(c, url)).await?);
        }
        Ok(out)
    }

    fn track(&self, c: &Clip, url: String) -> Track {
        Track {
            url,
            mime: c.mime.clone(),
            title: "Rondo 測試音".into(),
            artists: vec!["Rondo".into()],
            album: "Rondo 小檢查".into(),
            art: self.feed.as_ref().map(|f| f.url(COVER)).unwrap_or_default(),
            seconds: Some(c.seconds).filter(|s| *s > 0.0),
            size: Some(match &c.body {
                Body::Bytes(b) => b.len() as u64,
                Body::File(_, n) => *n,
            }),
            rate: Some(c.rate).filter(|r| *r > 0),
            bits: Some(c.bits).filter(|b| *b > 0),
            channels: Some(2),
            ..Track::default()
        }
    }

    async fn insert(&mut self, t: Track) -> Result<u32> {
        let p = self.player()?;
        let (_, ids) = p.ids().await?;
        // 狀態可能慢一秒，剛放的還看不到，所以以我們記的為準
        let after = self.mine.last().or(ids.last()).copied().unwrap_or(0);
        self.half = Some((t.url.clone(), ids));
        let t0 = Instant::now();
        let id = match p.insert(after, &t.url, &t.didl()).await {
            // 可能已經放進去了：看清單最後面
            Err(Error::Timeout) => {
                self.sleep(1.5).await;
                let (_, ids) = p.ids().await?;
                let last = ids[ids.len().saturating_sub(12)..].to_vec();
                self.entries(&last).await?.iter().find(|e| e.uri == t.url).map(|e| e.id).ok_or(Error::Timeout)?
            }
            r => r?,
        };
        self.report.push("insert_ms", json!(t0.elapsed().as_millis() as u64));
        self.mine.push(id);
        self.half = None;
        Ok(id)
    }

    /// 停掉，拿掉這一段放的
    async fn remove_mine(&mut self) -> Result<()> {
        if !self.touched.list {
            return Ok(());
        }
        self.quiet().await?;
        let p = self.player()?;
        for id in std::mem::take(&mut self.mine) {
            let _ = p.delete(id).await;
        }
        if let Some(f) = &self.feed {
            f.drop_all();
        }
        Ok(())
    }

    /// 清單裡全部認得出是我們的都拿掉，包括上次沒收拾的。回傳拿掉幾首
    async fn sweep(&mut self) -> Result<usize> {
        let p = self.player()?;
        let (_, ids) = p.ids().await?;
        let half = |e: &Entry| self.half.as_ref().is_some_and(|(url, had)| *url == e.uri && !had.contains(&e.id));
        let mine: Vec<u32> = self.entries(&ids).await?.iter().filter(|e| ours(&e.uri) || half(e) || self.remote.iter().any(|t| t.url == e.uri && self.mine.contains(&e.id))).map(|e| e.id).collect();
        for id in &mine {
            p.delete(*id).await?;
        }
        self.mine.clear();
        self.half = None;
        Ok(mine.len())
    }

    /// 從第一首播到最後一首，看它怎麼走。`push`：自己停住時推一把。
    /// `seconds` 是每一首的長度；只有一首時是最多播多久
    async fn play(&mut self, ids: &[u32], seconds: &[f64], push: bool) -> Result<Run> {
        let p = self.player()?;
        let mut r = Run { starts: vec![None; ids.len()], reached: vec![0; ids.len()], details: vec![None; ids.len()], ..Run::default() };
        let all: f64 = seconds.iter().sum::<f64>() + 25.0;
        let begin = Instant::now();
        p.seek_id(ids[0]).await?;
        let mut cur = 0;
        let mut rounds = 0;
        let mut stopped: Option<Instant> = None;
        loop {
            let asked = Instant::now();
            let s = p.status().await?;
            rounds += 1;
            // 剛說 SeekId 時問到的可能還是之前停著的樣子
            let on = s.id.and_then(|id| ids.iter().position(|i| *i == id)).filter(|_| s.transport != Transport::Stopped);
            if let Some(i) = on {
                r.started |= s.transport == Transport::Playing;
                if r.starts[i].is_none() {
                    r.starts[i] = Some(asked);
                }
                cur = i;
                r.reached[i] = r.reached[i].max(s.seconds);
                if s.seconds >= 2 && r.details[i].is_none() {
                    r.details[i] = p.details().await.ok();
                }
            }
            r.last = Some(s);
            let enough = ids.len() == 1 && s.seconds as f64 >= seconds[0];
            if enough || !r.started && self.since(begin) > 20.0 || self.since(begin) > all {
                break;
            }
            if r.started && s.transport == Transport::Stopped {
                let since = *stopped.get_or_insert(asked);
                if cur + 1 == ids.len() && self.since(since) > 0.5 {
                    r.end = Some(since);
                    break;
                }
                if self.since(since) > 2.5 {
                    r.halts.push(cur);
                    r.end = Some(since);
                    if !push {
                        break;
                    }
                    cur += 1;
                    p.seek_id(ids[cur]).await?;
                    stopped = None;
                    self.until(8.0, |s| s.transport != Transport::Stopped).await?;
                }
            } else {
                stopped = None;
            }
            self.sleep(0.08).await;
        }
        r.step = self.since(begin) / rounds.max(1) as f64;
        Ok(r)
    }

    /// 播放機來拿過我們的檔案嗎
    fn reached(&self) -> bool {
        self.feed.as_ref().is_some_and(|f| f.all().iter().any(|h| h.player && h.name != COVER))
    }

    fn mime(&self, ext: &str) -> String {
        let all = mimes(ext);
        all.iter().find(|m| self.formats.iter().any(|f| f == *m)).or(all.first()).copied().unwrap_or("audio/wav").to_owned()
    }

    /// 做一首：在另一條執行緒算，192 kHz 的一分鐘要一兩秒
    async fn clip(&self, name: &str, ext: &str, make: impl FnOnce() -> Pcm + Send + 'static) -> Clip {
        let kind = ext.to_owned();
        let work = tokio::task::spawn_blocking(move || {
            let p = make();
            let b = match kind.as_str() {
                "flac" => tone::flac(&p),
                "aiff" => tone::aiff(&p),
                _ => tone::wav(&p),
            };
            (p.rate, p.bits, p.seconds(), b)
        });
        let (rate, bits, seconds, b) = work.await.unwrap_or_default();
        Clip {
            name: format!("{name}.{ext}"),
            label: format!("{} {}/{bits}", ext.to_uppercase(), rate as f64 / 1000.0),
            mime: self.mime(ext),
            seconds,
            rate,
            bits,
            body: Body::Bytes(Arc::new(b)),
            trick: Trick::default(),
        }
    }

    /// 這幾首各是怎麼被拿走的
    fn fetched(&mut self, key: &str, clips: &[Clip], r: &Run) {
        let Some(f) = &self.feed else { return };
        let mut out = Vec::new();
        for (i, c) in clips.iter().enumerate() {
            let hits = f.hits(&c.name);
            let ago = |t: Option<Instant>| t.map(|t| round(self.between(t, Instant::now())));
            let start = r.starts.get(i).copied().flatten();
            let lead = start.zip(hits.first()).map(|(s, h)| round(self.between(h.at, s)));
            let all: Vec<Value> = hits
                .iter()
                .map(|h| {
                    let got = h.sent.last().map_or(0, |s| s.1);
                    json!({"method": h.method, "range_from": h.range, "status": h.status, "sent_to": got, "took_s": h.end.map(|e| round(self.between(h.at, e))), "we_cut": h.cut, "ago_s": ago(Some(h.at))})
                })
                .collect();
            let d = r.details.get(i).and_then(Option::as_ref);
            out.push(json!({
                "clip": c.label, "size": match &c.body { Body::Bytes(b) => b.len() as u64, Body::File(_, n) => *n }, "seconds": round(c.seconds), "asked_before_start_s": lead, "started_ago_s": ago(start),
                "reached_s": r.reached.get(i), "requests": all,
                "says": d.map(|d| json!({"rate": d.rate, "bits": d.bits, "codec": d.codec, "lossless": d.lossless, "bitrate": d.bitrate, "duration": d.duration})),
            }));
        }
        let s = r.last.unwrap_or_default();
        self.report.data(
            key,
            json!({"clips": out, "halted_after": r.halts, "started": r.started, "poll_s": round(r.step),
                "at_end": {"transport": format!("{:?}", s.transport), "id": s.id.is_some(), "seconds": s.seconds}}),
        );
    }

    /// 一直沒有來拿檔：多半是電腦的防火牆
    async fn nobody(&mut self) -> String {
        self.ui.say(t!(
            "U2 沒有來拿測試音。多半是這台電腦的防火牆擋住了。\n\
             ・如果跳出「要接受傳入的網路連線嗎？」，請按「允許」。\n\
             ・沒看到的話：「系統設定 → 網路 → 防火牆」，先暫時關掉，做完再打開。",
            "The U2 did not come to fetch the test tone. This computer's firewall probably blocked it.\n\
             ・If a window asked about accepting incoming network connections, choose Allow.\n\
             ・Otherwise: System Settings → Network → Firewall, turn it off for now and back on afterwards."
        ));
        self.ui.ask("firewall", t!("要再試一次嗎？", "Try again?"), &[("again", t!("再試一次", "Try again")), ("skip", t!("略過播放", "Skip playback"))]).await
    }

    // ---------- 連續播 ----------

    async fn row(&mut self) -> Result<()> {
        self.report.head(t!("播完一首會不會停", "Does it stop after each song"));
        self.ui.say(t!("正在準備測試音……", "Preparing test tones…"));
        let mut clips = Vec::new();
        for (i, (ext, rate, bits)) in [("wav", 44100, 16), ("wav", 44100, 16), ("wav", 96000, 24), ("wav", 192000, 24), ("flac", 44100, 16), ("flac", 96000, 24)].into_iter().enumerate() {
            clips.push(self.clip(&format!("row{i}"), ext, move || tone::melody(i, rate, bits, 8.0)).await);
        }
        let r = loop {
            self.ui.say(t!("正在放六段小旋律，每段 8 秒，大約 50 秒。請聽聽看。", "Playing six short melodies, 8 seconds each, about 50 seconds. Please listen."));
            let ids = self.add(&clips).await?;
            let seconds: Vec<f64> = clips.iter().map(|c| c.seconds).collect();
            let r = self.play(&ids, &seconds, true).await?;
            if r.started || self.reached() || self.nobody().await == "skip" {
                break r;
            }
            self.remove_mine().await?;
        };
        self.fetched("row", &clips, &r);
        if !r.started {
            let came = self.reached();
            self.report.note(
                t!("放得出來嗎", "Did it play"),
                if came { t!("U2 有來拿檔，但沒有開始播", "the U2 fetched the file but did not play") } else { t!("U2 沒有來拿檔（可能是防火牆）", "the U2 never fetched the file (firewall?)") },
            );
            return Ok(());
        }
        let halts = r.halts.len();
        self.report.note(t!("自己接到下一首", "Goes on by itself"), if halts == 0 { t!("會，六首都接著播", "yes, all six in a row") } else { t!("不會，停了 {halts} 次", "no, stopped {halts} times") });
        // 中間的每一首：看到它到看到下一首，減掉它的長度
        let mut gaps = Vec::new();
        for i in 1..clips.len() {
            let to = r.starts.get(i + 1).copied().flatten().or(r.end.filter(|_| i + 1 == clips.len()));
            if let (Some(a), Some(b), false, false) = (r.starts[i], to, r.halts.contains(&i), r.halts.contains(&(i - 1))) {
                let over = round(self.between(a, b) - clips[i].seconds);
                let next = clips.get(i + 1).map_or("end", |c| &c.label);
                gaps.push(json!({"after": clips[i].label, "next": next, "extra_s": over}));
            }
        }
        if let Some(most) = gaps.iter().filter_map(|g| g["extra_s"].as_f64()).max_by(f64::total_cmp) {
            let [a, b] = [sec(most.max(0.0)), sec(r.step)];
            self.report.note(t!("換歌多花的時間", "Extra time between songs"), [format!("最多約 {}（量的誤差約 {}）", a[0], b[0]), format!("at most about {} (error about {})", a[1], b[1])]);
        }
        self.report.data("gaps", gaps);
        self.report.note(t!("整份播完之後", "After the last one"), ending(&r.last.unwrap_or_default(), &self.mine, self.before.as_ref()));
        self.early(&clips, &r);
        let said = self
            .ui
            .ask(
                "hear_row",
                t!("六段旋律都聽到了嗎？", "Did you hear all six melodies?"),
                &[
                    ("all", t!("都聽到了", "All of them")),
                    ("some", t!("少了幾段，或中間停很久", "Some missing, or long pauses")),
                    ("noise", t!("有雜音或怪聲", "Noise or strange sound")),
                    ("none", t!("完全沒聲音", "No sound at all")),
                ],
            )
            .await;
        self.said(t!("聽到的", "Heard"), "hear_row", &said);
        Ok(())
    }

    /// 多早開始抓下一首
    fn early(&mut self, clips: &[Clip], r: &Run) {
        let Some(f) = &self.feed else { return };
        let leads: Vec<f64> = (1..clips.len()).filter_map(|i| Some(self.between(f.hits(&clips[i].name).first()?.at, r.starts[i]?))).collect();
        if let Some(least) = leads.iter().copied().min_by(f64::total_cmp) {
            let most = leads.iter().copied().fold(0.0, f64::max);
            self.report.note(t!("提前多久拿下一首", "Fetches the next song ahead by"), t!("{least:.1}～{most:.1} 秒", "{least:.1}–{most:.1} s"));
        }
    }

    fn said(&mut self, label: T, key: &str, said: &str) {
        let v = match said {
            "all" | "fine" => t!("正常", "fine"),
            "yes" => t!("看得到，不用密碼", "visible, no password"),
            "some" => t!("少了幾段或停很久", "some missing or long pauses"),
            "noise" => t!("有雜音", "noise"),
            "none" => t!("沒聲音", "no sound"),
            "click" => t!("有一點斷或雜音", "small gap or click"),
            "gap" => t!("明顯停了一下", "clear gap"),
            "both" => t!("歌名和圖都有", "title and picture"),
            "title" => t!("只有歌名", "title only"),
            "nothing" => t!("都沒有", "neither"),
            "noapp" => t!("沒有看", "did not check"),
            "unsure" => t!("聽不出來", "not sure"),
            "no" => t!("沒有", "no"),
            "password" => t!("看得到，要密碼", "visible, needs a password"),
            _ => t!("略過", "skipped"),
        };
        self.report.note(label, v);
        self.report.data(key, said);
    }

    // ---------- 聽交界 ----------

    async fn join(&mut self) -> Result<()> {
        self.report.head(t!("連著的兩首有沒有斷", "Gap between two joined songs"));
        for ext in ["flac", "wav"] {
            let (a, b) = tone::pad(44100, 16, 14.0).halves();
            let clips = [self.clip("half1", ext, move || a).await, self.clip("half2", ext, move || b).await];
            let kind = ext.to_uppercase();
            let said = loop {
                self.ui.say(t!(
                    "現在放一段連續的長音（{kind}），其實是切開的兩首。第 7 秒是交界，請注意聽那裡有沒有斷掉或「啪」一聲。",
                    "Now one long steady sound ({kind}), really two songs cut in the middle. The join is at 7 seconds: listen for a gap or a click there."
                ));
                let ids = self.add(&clips).await?;
                let r = self.play(&ids, &[7.0, 7.0], true).await?;
                self.fetched(&format!("join_{ext}"), &clips, &r);
                let key = if ext == "flac" { "join_flac" } else { "join_wav" };
                let said = self
                    .ui
                    .ask(
                        key,
                        t!("中間聽起來怎麼樣？", "How did the middle sound?"),
                        &[
                            ("fine", t!("完全連著", "Perfectly joined")),
                            ("click", t!("有一點斷或「啪」一聲", "A tiny gap or click")),
                            ("gap", t!("明顯停了一下", "A clear pause")),
                            ("unsure", t!("聽不出來", "Not sure")),
                            ("again", t!("再聽一次", "Play again")),
                        ],
                    )
                    .await;
                self.remove_mine().await?;
                if said != "again" {
                    break said;
                }
            };
            self.said(same(kind), &format!("hear_join_{ext}"), &said);
        }
        Ok(())
    }

    // ---------- 控制 ----------

    async fn control(&mut self) -> Result<()> {
        self.report.head(t!("控制的反應", "Controls"));
        self.ui.say(t!("正在準備……", "Preparing…"));
        let p = self.player()?;
        let long = self.clip("long", "wav", || tone::pad(192_000, 24, 60.0)).await;
        let tails = [self.clip("tail1", "wav", || tone::melody(1, 44100, 16, 8.0)).await, self.clip("tail2", "wav", || tone::melody(2, 44100, 16, 8.0)).await];
        let clips = [vec![long.clone()], tails.to_vec()].concat();
        self.ui.say(t!("正在試暫停、跳到後面、換歌，大約一分鐘。聲音會斷斷續續，是正常的。", "Trying pause, seek and skip for about a minute. The sound will stop and start; that is normal."));
        let ids = self.add(&clips).await?;
        // 清單的權杖：剛拿就問有沒有變，upmpdcli 會答反
        let token = p.ids().await?.0;
        self.report.data("id_array_changed_right_away", p.changed(token).await.ok());
        // 插在沒有的編號後面：ohPipeline 說 800，upmpdcli 放到最後
        let url = self.feed()?.url("nowhere.wav");
        let t = Track { url: url.clone(), mime: self.mime("wav"), title: "Rondo 測試音".into(), ..Track::default() };
        match p.insert(4_000_000_000, &url, &t.didl()).await {
            Ok(id) => {
                self.report.data("insert_after_unknown", "accepted");
                p.delete(id).await?;
            }
            Err(e) if e.lost() => return Err(e),
            Err(e) => self.report.data("insert_after_unknown", e.code().map_or(json!(wrong(&e)[1]), |c| json!(c))),
        }

        let t0 = Instant::now();
        p.seek_id(ids[0]).await?;
        let began = self.until(20.0, |s| s.transport == Transport::Playing && s.id == Some(ids[0]) && s.seconds >= 1).await?;
        self.report.data("start_to_one_second_s", began.map(round));
        if began.is_none() {
            self.report.note(t!("192 kHz 的長音", "192 kHz long tone"), t!("沒有開始播", "did not start"));
            return Ok(());
        }
        // 在播的時候又叫它播
        self.sleep(4.0).await;
        let was = p.status().await?.seconds;
        p.play().await?;
        let back = self.until(2.5, |s| s.seconds + 2 <= was).await?.is_some();
        self.report.note(t!("在播時又按播放，會從頭來", "Pressing play again restarts the song"), yes(back));
        self.report.data("play_again_restarts", back);
        // 緩衝：這時拿到的比播到的多多少
        self.sleep(3.0).await;
        self.buffer(&long, p.status().await?.seconds);

        p.pause().await?;
        let lag = self.until(5.0, |s| s.transport == Transport::Paused).await?;
        self.report.note(t!("按暫停到它說暫停了", "Pause shows after"), lag.map_or(t!("五秒內沒有變", "no change in 5 s"), sec));
        self.report.data("pause_lag_s", lag.map(round));
        let at = p.status().await?.seconds;
        self.sleep(2.0).await;
        self.report.data("moves_while_paused_s", p.status().await?.seconds.saturating_sub(at));
        // 暫停著跳：upmpdcli 還是停著，ohPipeline 會開始播
        let ok = p.seek(20).await;
        self.report.data("seek_while_paused", ok.as_ref().err().map_or("ok".into(), |e| wrong(e)[1].clone()));
        self.sleep(1.5).await;
        let s = p.status().await?;
        self.report.data("after_seek_while_paused", json!({"transport": format!("{:?}", s.transport), "seconds": s.seconds}));
        self.report.note(t!("暫停時跳秒數，會開始播", "Seeking while paused starts playback"), yes(s.transport == Transport::Playing));
        if s.transport == Transport::Paused {
            p.play().await?;
            let lag = self.until(5.0, |s| s.transport == Transport::Playing).await?;
            self.report.data("resume_lag_s", lag.map(round));
        }
        self.sleep(2.0).await;
        // 播著跳到後面
        p.seek(50).await?;
        let lag = self.until(10.0, |s| s.seconds >= 50 && s.transport == Transport::Playing).await?;
        self.report.note(t!("拉進度到開始播", "Seek takes"), lag.map_or(t!("十秒內沒有到", "not within 10 s"), sec));
        self.report.data("seek_lag_s", lag.map(round));
        // 播到底，看下一首什麼時候抓的
        let next = self.until(25.0, |s| s.id == Some(ids[1]) && s.transport == Transport::Playing).await?;
        self.report.data("long_to_next_s", next.map(round));
        let now = Instant::now();
        let first = self.feed()?.hits("tail1.wav").first().map(|h| h.at);
        if let (Some(_), Some(h)) = (next, first) {
            let lead = self.between(h, now);
            self.report.note(t!("長的歌，提前多久拿下一首", "Long song: fetches the next one ahead by"), sec(lead));
            self.report.data("long_next_lead_s", round(lead));
        }
        // 拿掉正在播的
        self.sleep(2.0).await;
        p.delete(ids[1]).await?;
        self.mine.retain(|i| *i != ids[1]);
        self.sleep(3.0).await;
        let s = p.status().await?;
        let on = s.id == Some(ids[2]) && s.transport == Transport::Playing;
        self.report.note(t!("拿掉正在播的那首", "Removing the playing song"), if on { t!("接著播下一首", "goes on to the next") } else { t!("停下來", "stops") });
        self.report.data("delete_playing_goes_on", on);
        // 最後一首按下一首
        p.seek_id(ids[2]).await?;
        self.until(10.0, |s| s.id == Some(ids[2]) && s.seconds >= 1).await?;
        let r = p.next().await;
        self.sleep(1.5).await;
        let s = p.status().await?;
        self.report.data("next_on_last", json!({"error": r.err().map(|e| wrong(&e)[1].clone()), "transport": format!("{:?}", s.transport), "id": place(&s, &self.mine, self.before.as_ref())}));
        self.like();
        let hits: Vec<Value> = self.feed()?.hits("long.wav").iter().map(|h| json!({"at_s": round(self.between(t0, h.at)), "method": h.method, "range_from": h.range, "sent_to": h.sent.last().map(|s| s.1)})).collect();
        self.report.data("long_requests", hits);

        self.quiet().await?;
        self.app(ids[0]).await
    }

    /// 播到 `at` 秒的時候，手上有多少還沒播的
    fn buffer(&mut self, c: &Clip, at: u32) {
        let Some(f) = &self.feed else { return };
        let per = (c.rate * c.bits / 4) as f64;
        let hits = f.hits(&c.name);
        let size = match &c.body {
            Body::Bytes(b) => b.len() as u64,
            Body::File(_, n) => *n,
        };
        let top = hits.iter().filter_map(|h| h.sent.last()).map(|s| s.1).max().unwrap_or(0);
        let ahead = (top as f64 - at as f64 * per).max(0.0);
        let mb = ahead / 1e6;
        // 前兩秒有多快，也就是這段網路跟不跟得上
        let fast = hits.first().and_then(|h| {
            let end = h.at + Duration::from_secs(2);
            let last = h.sent.iter().take_while(|s| s.0 <= end).last()?;
            Some(last.1 as f64 * 8.0 / 1e6 / last.0.duration_since(h.at).as_secs_f64().max(0.01))
        });
        if top >= size {
            self.report.note(t!("緩衝", "Buffer"), t!("整首（{} MB）一口氣拿完", "took the whole song ({} MB) at once", size / 1_000_000));
        } else {
            let s = ahead / per;
            self.report.note(t!("緩衝", "Buffer"), t!("大約多拿 {mb:.0} MB（192 kHz 約 {s:.0} 秒）", "about {mb:.0} MB ahead ({s:.0} s at 192 kHz)"));
        }
        self.report.data("buffer", json!({"ahead_bytes": ahead as u64, "whole": top >= size, "played_s": at, "mbit_s_first_2s": fast.map(round)}));
        let ranged = f.all().iter().any(|h| h.player && h.name != COVER && h.range.is_some());
        self.report.note(t!("拿檔會用 Range", "Uses Range requests"), yes(ranged));
        self.report.data("uses_range", ranged);
        let agent = f.all().iter().find(|h| h.player && h.name != COVER).map(|h| h.agent.clone());
        self.report.data("user_agent", agent);
    }

    /// 像哪一種：把前面幾個問題的答案合起來看
    fn like(&mut self) {
        let is = |k: &str| self.report.get(k).cloned();
        let votes = [
            is("play_again_restarts").and_then(|v| v.as_bool()),
            is("delete_playing_goes_on").and_then(|v| v.as_bool()),
            is("insert_after_unknown").map(|v| v.is_number() && v != 501),
            is("id_array_changed_right_away").and_then(|v| v.as_bool()).map(|b| !b),
        ];
        let (oh, up) = (votes.iter().filter(|v| **v == Some(true)).count(), votes.iter().filter(|v| **v == Some(false)).count());
        self.report.data("like_votes", json!({"ohPipeline": oh, "upmpdcli": up}));
        let who = if oh > up { t!("ohPipeline", "ohPipeline") } else { t!("upmpdcli", "upmpdcli") };
        self.report.note(t!("行為比較像", "Behaves more like"), [format!("{}（{oh} 比 {up}）", who[0]), format!("{} ({oh} to {up})", who[1])]);
    }

    /// LUMIN 的 App 看得到我們給的歌名與圖嗎
    async fn app(&mut self, id: u32) -> Result<()> {
        let p = self.player()?;
        p.seek_id(id).await?;
        self.ui.say(t!(
            "現在放著一段長音。請打開 LUMIN 的 App，看「正在播放」：歌名應該是「Rondo 測試音」，圖是橘色的。",
            "A long tone is playing. Open the LUMIN app and look at “now playing”: the title should be “Rondo 測試音” with an orange picture."
        ));
        let said = self
            .ui
            .ask(
                "app",
                t!("App 上看得到嗎？", "Do you see them in the app?"),
                &[
                    ("both", t!("歌名和橘色的圖都有", "Both title and orange picture")),
                    ("title", t!("只有歌名", "Only the title")),
                    ("nothing", t!("都沒有", "Neither")),
                    ("noapp", t!("沒有 App，略過", "No app, skip")),
                ],
            )
            .await;
        self.said(t!("LUMIN App 顯示", "LUMIN app shows"), "app", &said);
        let c = covers(&self.feed()?.all());
        let (own, other) = (c["player"].as_u64().unwrap_or(0) > 0, c["others"].as_u64().unwrap_or(0) > 0);
        self.report.note(
            t!("封面是誰來拿的", "Who fetched the picture"),
            match (own, other) {
                (true, true) => t!("U2 和別台（手機、平板）都有", "both the U2 and another device"),
                (true, false) => t!("只有 U2", "only the U2"),
                (false, true) => t!("只有別台（手機、平板的 App）", "only another device (the app)"),
                (false, false) => t!("沒有人", "nobody"),
            },
        );
        Ok(())
    }

    // ---------- 怎麼拿檔 ----------

    async fn fetch(&mut self) -> Result<()> {
        self.report.head(t!("拿檔出問題時", "When fetching goes wrong"));
        self.ui.say(t!("現在故意在中途斷線，看 U2 會不會自己接回來。大約 30 秒。", "Now I cut the connection on purpose to see whether the U2 recovers. About 30 seconds."));
        let mut cut = self.clip("cut", "wav", || tone::melody(3, 44100, 16, 20.0)).await;
        let per = (cut.rate * cut.bits / 4) as f64;
        let at = (8.0 * per) as u64;
        // 比播得快一點點，這樣斷的時候它一定還沒拿完
        cut.trick = Trick { rate: Some(per * 1.4 * self.cfg.speed), cut: Some((at, Duration::from_secs_f64(1.5 / self.cfg.speed))) };
        let after = self.clip("after", "wav", || tone::melody(4, 44100, 16, 5.0)).await;
        let clips = [cut, after];
        let ids = self.add(&clips).await?;
        let r = self.play(&ids, &[20.0, 5.0], false).await?;
        self.fetched("cut", &clips, &r);
        let hits = self.feed()?.hits("cut.wav");
        let broke = hits.iter().position(|h| h.cut);
        let again: Vec<&Hit> = broke.map_or(Vec::new(), |i| hits[i + 1..].iter().collect());
        let from = again.iter().find(|h| h.status == 206 || h.status == 200).map(|h| h.range.unwrap_or(0));
        let whole = r.reached[0] >= 18;
        self.report.note(
            t!("中途斷線", "Connection cut"),
            match (broke, from) {
                (None, _) => t!("沒有斷到（它換了別的拿法）", "could not cut (it fetches differently)"),
                (_, None) => t!("沒有回來拿", "did not come back"),
                (_, Some(0)) => t!("回來從頭拿", "came back and started over"),
                (_, Some(_)) => t!("回來接著拿", "came back and continued"),
            },
        );
        let s = r.reached[0];
        self.report.note(t!("斷線的那首", "The cut song"), if whole { t!("播到最後", "played to the end") } else { t!("只播到第 {s} 秒", "played only to {s} s") });
        self.report.data("cut_result", json!({"tries": again.len(), "back_from": from, "cut_at": at, "reached_s": s, "next_played": r.starts[1].is_some(),
            "first_try_after_s": broke.zip(again.first()).and_then(|(i, h)| Some(round(self.between(hits[i].end?, h.at))))}));
        self.remove_mine().await?;

        self.ui.say(t!("現在中間放一首拿不到的歌，看 U2 會跳過還是停下來。大約 20 秒。", "Now a song that cannot be fetched in the middle: does the U2 skip it or stop? About 20 seconds."));
        let clips = [
            self.clip("one", "wav", || tone::melody(5, 44100, 16, 8.0)).await,
            Clip { name: "gone.wav".into(), label: "404".into(), body: Body::Bytes(Arc::default()), ..self.clip("x", "wav", || tone::melody(0, 44100, 16, 8.0)).await },
            self.clip("three", "wav", || tone::melody(0, 44100, 16, 6.0)).await,
        ];
        let mut ids = self.add(&clips[..1]).await?;
        let t = self.track(&clips[1], self.feed()?.url("gone.wav"));
        ids.push(self.insert(t).await?);
        ids.extend(self.add(&clips[2..]).await?);
        let r = self.play(&ids, &[8.0, 8.0, 6.0], false).await?;
        self.fetched("missing", &clips, &r);
        self.report.note(
            t!("有一首拿不到", "One song missing"),
            if r.starts[2].is_some() { t!("跳過，播下一首", "skipped it and went on") } else { t!("停下來", "stopped") },
        );
        self.report.data("missing_result", json!({"went_on": r.starts[2].is_some(), "id_at_stop": place(&r.last.unwrap_or_default(), &ids, self.before.as_ref()), "tries": self.feed()?.hits("gone.wav").len()}));
        Ok(())
    }

    // ---------- 其他格式 ----------

    async fn formats_too(&mut self) -> Result<()> {
        self.report.head(t!("其他格式", "Other formats"));
        let aiff = self.clip("other", "aiff", || tone::melody(2, 44100, 16, 6.0)).await;
        self.single(aiff, "AIFF", "hear_aiff").await?;
        let b = tokio::task::spawn_blocking(|| tone::dsf(1, 7.0)).await.unwrap_or_default();
        let dsf = Clip { name: "other.dsf".into(), label: "DSF DSD64".into(), mime: self.mime("dsf"), seconds: 7.0, rate: 2_822_400, bits: 1, body: Body::Bytes(Arc::new(b)), trick: Trick::default() };
        self.single(dsf, "DSD64（DSF）", "hear_dsf").await
    }

    /// 放一首，問聽不聽得到
    async fn single(&mut self, c: Clip, what: &str, key: &'static str) -> Result<()> {
        self.ui.say(t!("正在放：{what}", "Playing: {what}"));
        let long = if c.seconds > 0.0 { c.seconds } else { 12.0 };
        let r = match self.add(std::slice::from_ref(&c)).await {
            Ok(ids) => self.play(&ids, &[long.min(12.0)], false).await?,
            Err(e) if e.lost() => return Err(e),
            Err(e) => {
                self.report.note(same(what), [format!("U2 不收：{}", wrong(&e)[0]), format!("refused: {}", wrong(&e)[1])]);
                self.report.data(key, json!({"refused": wrong(&e)[1]}));
                return Ok(());
            }
        };
        self.fetched(&format!("{key}_run"), std::slice::from_ref(&c), &r);
        let said = self.hear(key, &same(what)).await;
        let d = r.details[0].clone().unwrap_or_default();
        self.said(same(what), key, &said);
        self.report.note(t!("　U2 說它是", "　The U2 says"), if r.started { same(format!("{} {} kHz/{} {}", if d.codec.is_empty() { "?" } else { &d.codec }, d.rate as f64 / 1000.0, d.bits, c.mime)) } else { t!("沒有開始播（{}）", "did not start ({})", c.mime) });
        self.remove_mine().await
    }

    async fn hear(&self, key: &'static str, what: &T) -> String {
        let [zh, en] = what;
        let text = t!("剛剛的 {zh}，聽起來怎麼樣？", "How did {en} sound?");
        self.ui.ask(key, text, &[("fine", t!("正常", "Fine")), ("noise", t!("有雜音或怪聲", "Noise or strange")), ("none", t!("沒聲音", "No sound"))]).await
    }

    // ---------- L2 ----------

    async fn l2(&mut self, play: bool) -> Result<()> {
        self.report.head(t!("L2（音樂硬碟）", "L2 (music storage)"));
        self.ui.say(t!("正在找 L2……", "Looking for the L2…"));
        let all = if self.cfg.servers.is_empty() {
            look::servers(&self.cfg.search).await
        } else {
            let mut v = Vec::new();
            for u in &self.cfg.servers {
                v.extend(look::server(u).await);
            }
            v
        };
        self.report.data("media_servers", all.iter().map(|s| json!([s.maker, s.model, s.l2()])).collect::<Vec<_>>());
        for s in &all {
            if !plain(&s.name, &[&s.maker, &s.model]) {
                self.report.secret(&s.name);
            }
            for x in s.secret.iter().filter(|x| **x != s.name) {
                self.report.secret(x);
            }
            self.report.secret(&s.url.host);
        }
        let pick = match all.iter().filter(|s| s.l2()).count() {
            1 => Some(0),
            _ if all.is_empty() => None,
            _ => {
                let mut b: Vec<(String, T)> = all.iter().enumerate().map(|(i, s)| (i.to_string(), same(format!("{}（{} {}）", s.name, s.maker, s.model)))).collect();
                b.push(("no".into(), t!("都不是，略過", "None of these, skip")));
                self.ui.choose("which_l2", t!("哪一個是你的 L2？", "Which one is your L2?"), b).await.parse().ok()
            }
        };
        let Some(s) = pick.and_then(|i: usize| all.get(i)) else {
            self.report.note(t!("找得到嗎", "Found"), t!("沒有，略過", "no, skipped"));
            return Ok(());
        };
        self.report.note(t!("找得到嗎", "Found"), [format!("有：{} {}", s.maker, s.model), format!("yes: {} {}", s.maker, s.model)]);
        let r = self.direct(s, play).await;
        if let Err(e) = r {
            self.report.note(t!("直接向 L2 拿歌", "Playing straight from the L2"), wrong(&e));
        }
        self.remove_mine().await?;
        self.share(s).await;
        Ok(())
    }

    async fn direct(&mut self, s: &look::Server, play: bool) -> Result<()> {
        self.ui.say(t!("正在 L2 裡隨便找兩首歌……", "Picking any two songs on the L2…"));
        let songs = look::songs(s).await?;
        for t in &songs {
            self.report.secret(&t.url);
        }
        let Some(first) = songs.first() else {
            self.report.note(t!("裡面的歌", "Songs"), t!("一首都沒找到", "none found"));
            return Ok(());
        };
        let kinds: Vec<Value> = songs.iter().map(|t| json!({"mime": t.mime, "rate": t.rate, "bits": t.bits})).collect();
        self.report.data("l2_songs", kinds);
        if let Ok((status, mime, range)) = look::peek(&first.url).await {
            self.report.data("l2_file", json!({"status": status, "mime": mime, "range": range}));
            self.report.note(t!("從中間拿一段", "Partial requests"), yes(status == 206 && range));
        }
        if !play {
            return Ok(());
        }
        self.ui.say(t!("請 U2 直接向 L2 拿一首歌來放，放 10 秒。這時聲音完全不經過這台電腦。", "Asking the U2 to play a song straight from the L2 for 10 seconds. The sound does not pass through this computer."));
        self.remote = songs.clone();
        let mut ids = Vec::new();
        for t in songs {
            ids.push(self.insert(Track { title: "L2 的歌".into(), ..t }).await?);
        }
        let p = self.player()?;
        p.seek_id(ids[0]).await?;
        let began = self.until(20.0, |s| s.transport == Transport::Playing && s.seconds >= 1 && s.id == Some(ids[0])).await?;
        self.sleep(9.0).await;
        let d = p.details().await.unwrap_or_default();
        self.report.data("l2_play", json!({"started_after_s": began.map(round), "rate": d.rate, "bits": d.bits, "codec": d.codec, "duration": d.duration}));
        // 接到第二首：也是直接拿
        if let Some(id) = ids.get(1) {
            p.next().await?;
            let next = self.until(15.0, |s| s.transport == Transport::Playing && s.id == Some(*id) && s.seconds >= 1).await?;
            self.report.data("l2_next_after_s", next.map(round));
            self.sleep(3.0).await;
        }
        self.quiet().await?;
        self.report.note(t!("U2 直接向 L2 拿歌", "U2 plays straight from the L2"), began.map_or(t!("沒有開始播", "did not start"), |s| t!("可以，{s:.1} 秒後開始", "works, started after {s:.1} s")));
        let said = self.hear("hear_l2", &t!("L2 的歌", "the song from the L2")).await;
        self.said(t!("聽到的", "Heard"), "hear_l2", &said);
        Ok(())
    }

    /// 網路資料夾：只問它會說哪一版，其餘請使用的人看
    async fn share(&mut self, s: &look::Server) {
        let Some(ip) = s.url.ip() else { return };
        let smb = look::smb(ip.into(), self.cfg.smb).await;
        self.report.note(
            t!("網路資料夾（SMB）", "Network folder (SMB)"),
            match smb {
                Smb::Closed => t!("沒有開", "not open"),
                Smb::New(v) => t!("有，新版（0x{v:04x}）", "yes, new version (0x{v:04x})"),
                Smb::Old => t!("有，但像是舊的 SMB 1", "yes, but looks like old SMB 1"),
            },
        );
        self.report.data("smb", format!("{smb:?}"));
        self.ui.say(t!(
            "最後看一下 L2 的資料夾（我不會去看裡面有什麼）：\n\
             1. 打開 Finder，上面的選單按「前往 → 連接伺服器…」。\n\
             2. 輸入 smb:// 接著 L2 的位址（LUMIN App 的設定裡看得到），按「連接」。",
            "Now a look at the L2's folder (I do not look inside it):\n\
             1. In Finder, choose Go → Connect to Server… from the menu bar.\n\
             2. Type smb:// followed by the L2's address (shown in the LUMIN app settings) and press Connect."
        ));
        let said = self
            .ui
            .ask(
                "share",
                t!("看得到 L2 的資料夾嗎？", "Do you see the L2's folder?"),
                &[
                    ("yes", t!("看得到，不用密碼", "Yes, no password")),
                    ("password", t!("看得到，但要密碼", "Yes, but it asks for a password")),
                    ("no", t!("看不到", "No")),
                    ("skip", t!("略過", "Skip")),
                ],
            )
            .await;
        self.said(t!("Finder 連 L2", "Finder and the L2"), "share", &said);
    }

    // ---------- 音量 ----------

    async fn volume(&mut self, play: bool) -> Result<()> {
        self.report.head(t!("音量", "Volume"));
        let p = self.player()?;
        self.report.data("has_volume", p.has("Volume"));
        if !p.has("Volume") {
            self.report.note(t!("能不能調音量", "Volume control"), t!("沒有音量服務（可能設成固定音量）", "no volume service (probably set to fixed)"));
            return Ok(());
        }
        let c = p.volume_range().await;
        let (now, mute) = (p.volume().await?, p.mute().await.unwrap_or(false));
        if let Ok(c) = &c {
            self.report.note(t!("音量範圍", "Volume range"), t!("0～{}，每格 {} dB", "0–{}, {} dB per step", c.max, c.step as f64 / 1000.0));
            self.report.data("volume_range", json!([c.max, c.unity, c.steps, c.step]));
        }
        self.report.data("volume_at_max", c.as_ref().is_ok_and(|c| now == c.max));
        let fixed = self
            .ui
            .ask("fixed", t!("你的 U2 平常可以調音量嗎？", "Can you normally change the U2's volume?"), &[("adjustable", t!("可以", "Yes")), ("fixed", t!("不行，設成固定的", "No, it is fixed")), ("unsure", t!("不確定", "Not sure"))])
            .await;
        self.report.data("user_says_volume", fixed);
        if now < 4 || mute {
            self.report.note(t!("調小一下", "Turning down"), t!("現在音量太小或靜音，略過", "skipped: volume very low or muted"));
            return Ok(());
        }
        let to = now - 2;
        self.ui.say(t!("音量現在是 {now}。", "The volume is {now} now."));
        let said = self
            .ui
            .ask("volume", t!("可以把音量調小兩格（{now} 變 {to}），三秒後調回 {now} 嗎？", "May I turn it down two steps ({now} to {to}) and back to {now} after three seconds?"), &[("yes", t!("可以", "Yes")), ("no", t!("不要動", "Leave it"))])
            .await;
        if said != "yes" {
            self.report.note(t!("調小一下", "Turning down"), t!("選了不要", "declined"));
            return Ok(());
        }
        if play && self.reached() {
            let c = self.clip("volume", "wav", || tone::pad(44100, 16, 30.0)).await;
            let ids = self.add(&[c]).await?;
            p.seek_id(ids[0]).await?;
            self.until(10.0, |s| s.transport == Transport::Playing && s.seconds >= 1).await?;
        }
        // 問過之後他可能自己轉過
        let now = p.volume().await?;
        if now < 4 {
            return Ok(());
        }
        self.touched.volume = Some((now, now - 2));
        self.ui.say(t!("調小兩格……", "Two steps down…"));
        p.set_volume(now - 2).await?;
        let lag = self.volume_is(now - 2).await?;
        self.report.note(t!("調小一下", "Turning down"), lag.map_or(t!("沒有反應", "no effect"), |s| t!("有反應，{s:.1} 秒後看得到", "works, visible after {s:.1} s")));
        self.report.data("volume_lag_s", lag.map(round));
        self.sleep(3.0).await;
        self.volume_back().await?;
        Ok(())
    }

    async fn volume_is(&self, v: u32) -> Result<Option<f64>> {
        let p = self.player()?;
        let t = Instant::now();
        while self.since(t) < 4.0 {
            if p.volume().await? == v {
                return Ok(Some(self.since(t)));
            }
            self.sleep(0.05).await;
        }
        Ok(None)
    }

    /// 調回原本的。只有音量還是我們調成的那個數字才動：別人轉過就不管
    async fn volume_back(&mut self) -> Result<bool> {
        let Some((was, ours)) = self.touched.volume else { return Ok(true) };
        let p = self.player()?;
        // 問到的可能慢一秒：等它變成我們調的
        self.volume_is(ours).await?;
        let now = p.volume().await?;
        if now == ours {
            p.set_volume(was).await?;
        }
        let back = now != ours || self.volume_is(was).await?.is_some();
        if back {
            self.touched.volume = None;
        }
        self.report.data("volume_restored", if now == ours { json!(back) } else { json!("changed by someone") });
        Ok(back)
    }

    // ---------- 待機 ----------

    async fn standby(&mut self, play: bool) -> Result<()> {
        self.report.head(t!("待機與叫醒", "Standby and wake"));
        let p = self.player()?;
        self.ui.say(t!("接下來想試待機與叫醒：U2 會暗下來再亮起來，來回三次，大約一分鐘。", "Next, standby and wake: the U2 goes dark and comes back three times, about a minute."));
        let said = self.ui.ask("standby", t!("可以試嗎？", "May I try?"), &[("yes", t!("可以", "Yes")), ("no", t!("不要", "No"))]).await;
        if said != "yes" {
            self.report.note(t!("待機", "Standby"), t!("選了不要", "declined"));
            return Ok(());
        }
        let ids = p.ids().await?.1;
        self.touched.standby = true;

        self.ui.say(t!("第一次：待機……", "First: standby…"));
        let a = self.power(false, false).await?;
        let udn = p.device.udn.clone();
        let mut open = json!({"queue": p.ids().await.is_ok(), "description": Device::open(&p.device.location, Duration::from_secs(5)).await.is_ok()});
        open["search"] = json!(!ssdp::find_each(&self.cfg.search, |d| d.udn == udn).await.is_empty());
        self.report.note(t!("待機時連得到嗎", "Reachable in standby"), if open["queue"] == json!(true) { t!("連得到", "yes") } else { t!("連不到", "no") });
        self.report.data("in_standby", open);
        self.ui.say(t!("叫醒……", "Waking…"));
        let b = self.power(true, true).await?;
        self.wakeful().await?;

        self.ui.say(t!("第二次……", "Second time…"));
        let c = self.power(false, true).await?;
        let d = self.power(true, false).await?;
        self.wakeful().await?;
        let lumin = p.device.lumin();
        for (i, (label, v)) in [
            (t!("待機（OpenHome）", "Standby (OpenHome)"), &a),
            (t!("叫醒（LUMIN 的 UDP）", "Wake (LUMIN UDP)"), &b),
            (t!("待機（LUMIN 的 UDP）", "Standby (LUMIN UDP)"), &c),
            (t!("叫醒（OpenHome）", "Wake (OpenHome)"), &d),
        ]
        .into_iter()
        .enumerate()
        {
            let none = if !lumin && (i == 1 || i == 2) { t!("不是 LUMIN，沒有試", "not a LUMIN, not tried") } else { t!("沒反應", "no effect") };
            self.report.note(label, v.map_or(none, sec));
        }
        self.report.data("power_s", json!({"standby_openhome": a.map(round), "wake_udp": b.map(round), "standby_udp": c.map(round), "wake_openhome": d.map(round)}));
        self.report.data("queue_same_after_standby", p.ids().await?.1 == ids);

        if play && self.reached() {
            self.ui.say(t!("第三次：待機中直接叫它播……", "Third: asking it to play while in standby…"));
            let clip = self.clip("asleep", "wav", || tone::melody(0, 44100, 16, 8.0)).await;
            let ids = self.add(&[clip]).await?;
            self.power(false, false).await?;
            let r = p.seek_id(ids[0]).await;
            let on = self.until(8.0, |s| s.transport == Transport::Playing && s.seconds >= 2).await?.is_some();
            let still = p.standby().await?;
            self.report.note(
                t!("待機中直接播", "Playing from standby"),
                match (on, still) {
                    (true, false) => t!("自己醒來播", "wakes up and plays"),
                    (true, true) => t!("說在播，但還是待機", "says it plays but stays in standby"),
                    _ => t!("不會播", "does not play"),
                },
            );
            self.report.data("play_in_standby", json!({"error": r.err().map(|e| wrong(&e)[1].clone()), "plays": on, "still_standby": still}));
            self.wakeful().await?;
        }
        Ok(())
    }

    /// 送一次，等它的狀態變。`udp`：用 LUMIN 的 UDP 指令
    async fn power(&self, on: bool, udp: bool) -> Result<Option<f64>> {
        let p = self.player()?;
        if udp && !p.device.lumin() {
            return Ok(None);
        }
        let t = Instant::now();
        if !udp {
            match p.set_standby(!on).await {
                Err(e) if e.lost() => return Err(e),
                _ => {}
            }
        }
        // UDP 沒有回答，也可能掉了，所以送三次
        let mut left = if udp { 3 } else { 0 };
        while self.since(t) < 12.0 {
            if left > 0 {
                left -= 1;
                let _ = remote::send(p.device.ip, p.remote, if on { Key::Wake } else { Key::Standby }).await;
            }
            // 有的一待機就整台不理人，所以連不到也繼續等
            if p.standby().await == Ok(!on) {
                return Ok(Some(self.since(t)));
            }
            self.sleep(0.2).await;
        }
        Ok(None)
    }

    /// 確定醒著；叫不醒就請使用的人按
    async fn wakeful(&self) -> Result<()> {
        let p = self.player()?;
        while p.power(true).await.is_err() {
            self.ui.say(t!("叫不醒 U2。", "The U2 does not wake up."));
            let said = self.ui.ask("press", t!("請用 LUMIN 的 App 或機身的按鈕把 U2 打開，好了按「打開了」。", "Please turn on the U2 with the LUMIN app or its button, then press “It is on”."), &[("on", t!("打開了", "It is on")), ("skip", t!("略過", "Skip"))]).await;
            if said == "skip" {
                break;
            }
        }
        // 醒來後服務要一點時間才好
        self.sleep(1.0).await;
        Ok(())
    }

    // ---------- 自己的歌 ----------

    async fn yours(&mut self) -> Result<()> {
        self.report.head(t!("自己的歌", "Your own songs"));
        self.ui.say(t!(
            "可以拖幾首你自己的歌進來（最多 8 首），每首放 12 秒。最想知道的是 DSF、MP3、ALAC（.m4a）。\n歌會先複製一份給 U2 拿，做完就刪；原本的檔案不會動。報告只寫格式，不寫檔名。",
            "You may drop in some of your own songs (up to 8); each plays for 12 seconds. DSF, MP3 and ALAC (.m4a) are the most useful.\nA temporary copy is made for the U2 and deleted afterwards; your files are not touched. The report lists formats only, never file names."
        ));
        let (said, songs) = self.ui.songs("songs", t!("把歌拖到這裡", "Drop songs here"), &[("go", t!("開始放", "Play them")), ("skip", t!("略過", "Skip"))]).await;
        if said != "go" || songs.is_empty() {
            self.report.note(t!("自己的歌", "Own songs"), t!("略過", "skipped"));
            return Ok(());
        }
        for (i, Song { ext, path, size }) in songs.into_iter().enumerate() {
            let n = i + 1;
            let what = format!("{}. {}", n, ext.to_uppercase());
            let clip = Clip { name: format!("yours{n}.{ext}"), label: ext.to_uppercase(), mime: self.mime(&ext), seconds: 0.0, rate: 0, bits: 0, body: Body::File(path, size), trick: Trick::default() };
            const KEYS: [&str; 8] = ["hear_yours1", "hear_yours2", "hear_yours3", "hear_yours4", "hear_yours5", "hear_yours6", "hear_yours7", "hear_yours8"];
            self.single(clip, &what, KEYS[i.min(7)]).await?;
        }
        Ok(())
    }

    // ---------- 還原 ----------

    /// 照開始前記的還原。每一步都看過結果；連不到就等它回來
    async fn tidy(&mut self) {
        let Some(b) = self.before.take() else {
            // 還沒動到任何東西；只有可能叫醒過
            if self.touched.standby {
                if let Ok(p) = self.player() {
                    let _ = p.power(false).await;
                }
            }
            return;
        };
        self.report.head(t!("還原", "Restored"));
        self.ui.say(t!("正在還原……", "Restoring…"));
        let Ok(p) = self.player() else { return };
        let t = Instant::now();
        let mut done = false;
        while !done && t.elapsed() < Duration::from_secs(60) {
            // 停掉的那一刻可能有指令還在路上；剛刪掉的，清單也可能慢一秒才對
            self.sleep(1.2).await;
            match self.back(&p, &b).await {
                Ok(notes) => {
                    done = true;
                    notes.into_iter().for_each(|(k, v)| self.report.note(k, v));
                }
                Err(e) => {
                    self.report.push("restore_errors", json!(wrong(&e)[1]));
                    self.ui.say(t!("U2 沒有回答，再試試……", "The U2 is not answering, trying again…"));
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        if !done {
            self.report.note(
                t!("沒有還原完", "Not fully restored"),
                t!("U2 連不到。清單最後面如果有「Rondo 測試音」，請在 App 裡刪掉，或再打開這個工具一次", "the U2 cannot be reached. If “Rondo 測試音” is still at the end of the queue, delete it in the app or run this tool again"),
            );
        }
        self.report.data("restored", done);
        // 停著、又在第一首的，多半只是還沒開始
        if let (Some(n), true) = (b.at.filter(|n| b.playing || *n > 1), self.touched.list) {
            // 畫面上的提醒；報告裡只有第幾首
            self.report.note(t!("不能自動還原的", "Cannot be restored automatically"), t!("本來停在第 {n} 首，要自己再點一次", "it was at song {n}; please pick it again"));
        }
    }

    async fn back(&mut self, p: &Player, b: &Before) -> Result<Vec<(T, T)>> {
        let mut notes = Vec::new();
        self.volume_back().await?;
        if self.touched.standby && p.standby().await.unwrap_or(false) {
            // 醒著才改得了清單
            p.power(true).await?;
        }
        if self.touched.list {
            // 正在播我們的，或停著，才去停；使用的人自己點了別首就讓它播
            let ours_on = match p.id().await {
                Ok(Some(id)) => !b.list.iter().any(|e| e.id == id) || self.mine.contains(&id),
                _ => true,
            };
            if ours_on {
                self.quiet().await?;
            }
            self.sweep().await?;
            let ok = self.list_back(p, b).await?;
            let n = b.list.len();
            notes.push((
                t!("清單", "Queue"),
                if ok { t!("原本的 {n} 首都在，測試音都拿掉了", "all {n} songs are still there, test tones removed") } else { t!("測試音拿掉了；清單在檢查時被別人改過，沒有去動", "test tones removed; someone changed the queue meanwhile, left as is") },
            ));
            self.report.data("queue_restored", ok);
        }
        if self.touched.repeat {
            p.set_repeat(true).await?;
        }
        if self.touched.shuffle {
            p.set_shuffle(true).await?;
        }
        if let (true, Some(i)) = (self.touched.source, b.source) {
            p.set_source(i).await?;
            notes.push((t!("輸入來源", "Input source"), t!("切回原本的", "switched back")));
        }
        if let Some(was) = b.volume {
            // 對過才說一樣；不一樣就是使用的人自己轉的，不去動它
            let same = self.volume_is(was).await?.is_some();
            self.report.data("volume_same", same);
            notes.push((t!("音量", "Volume"), if same { t!("和開始時一樣", "same as at the start") } else { t!("和開始時不同（不是這個工具動的）", "different from the start (not changed by this tool)") }));
        }
        if self.touched.standby && b.standby {
            p.power(false).await?;
            notes.push((t!("待機", "Standby"), t!("回到待機", "back in standby")));
        }
        Ok(notes)
    }

    /// 對一次清單。少了原本的（重開過、來源切換弄丟）就整份放回去；多了別的就是有人在用，不動
    async fn list_back(&mut self, p: &Player, b: &Before) -> Result<bool> {
        let want: Vec<&str> = b.list.iter().map(|e| e.uri.as_str()).collect();
        for _ in 0..3 {
            // 剛刪的，清單可能慢一秒才對
            self.sleep(1.2).await;
            let ids = p.ids().await?.1;
            let now = self.entries(&ids).await?;
            let now: Vec<&str> = now.iter().map(|e| e.uri.as_str()).collect();
            if now == want {
                return Ok(true);
            }
            if now.iter().any(|u| !want.contains(u) && !ours(u)) {
                return Ok(false);
            }
            if now.iter().any(|u| ours(u)) {
                self.sweep().await?;
                continue;
            }
            self.report.data("queue_rebuilt", true);
            p.delete_all().await?;
            let mut after = 0;
            for e in &b.list {
                after = p.insert(after, &e.uri, &e.metadata).await?;
            }
        }
        Ok(false)
    }
}

/// 網址是我們放的
fn ours(uri: &str) -> bool {
    uri.contains(MARK)
}

fn round(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// 停下來時編號指著誰
fn place(s: &Status, mine: &[u32], before: Option<&Before>) -> String {
    let Some(id) = s.id else { return "none".into() };
    if let Some(i) = mine.iter().position(|m| *m == id) {
        return if i + 1 == mine.len() { "last".into() } else { format!("ours {}", i + 1) };
    }
    match before.and_then(|b| b.list.iter().position(|e| e.id == id)) {
        Some(0) => "first of queue".into(),
        Some(_) => "in the queue".into(),
        None => "unknown".into(),
    }
}

fn ending(s: &Status, mine: &[u32], before: Option<&Before>) -> T {
    let sec = s.seconds;
    let at = place(s, mine, before);
    let zh = match at.as_str() {
        "none" => "沒有目前這一首".to_owned(),
        "last" => "停在最後一首".into(),
        "first of queue" | "ours 1" => "回到第一首".into(),
        x => x.to_owned(),
    };
    [format!("{zh}，{sec} 秒"), format!("{at}, {sec} s")]
}
