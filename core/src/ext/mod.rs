//! 外部資料：背景慢慢抓，正在看或正在播的優先；查過的（包含查無結果）都記下來。
//!
//! 每一類來源各有一條執行緒，彼此不等待；頻率由 `net` 控制。進度全部來自資料庫，隨時中斷都能接著做。
pub mod bangumi;
mod bulk;
mod cast;
pub mod credit;
mod crew;
pub mod fetch;
pub mod judge;
pub mod local;
pub mod missing;
pub mod net;
pub mod offline;
pub mod songs;
pub mod store;
pub mod view;
pub mod which;
pub mod zh;

use crate::db::{lock, Db};
use crate::library::{now, Result};
use crate::jobs::Jobs;
use crate::steady;
use fetch::Found;
use net::{Fail, Net, Web};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use store::{Item, Store};

#[derive(Clone, Debug, PartialEq)]
struct Task {
    kind: &'static str,
    key: String,
    /// 查詢用的名稱（作品）或曲目編號（歌詞）
    arg: String,
}

/// 一類來源：排隊中的工作與喚醒用的旗標。
#[derive(Default)]
struct Lane {
    urgent: Mutex<VecDeque<Task>>,
    wake: Condvar,
    /// 每次叫醒加一；決定休息之前若已經變了，就不休息
    calls: AtomicUsize,
    /// 上一次連不上或對方忙線
    down: AtomicBool,
}

impl Lane {
    fn call(&self) {
        let _q = lock(&self.urgent);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_all();
    }
}

const MUSICBRAINZ: usize = 0;
const WIKI: usize = 1;
const LYRICS: usize = 2;
const ANILIST: usize = 3;
const ART: usize = 4;
const BANGUMI: usize = 5;
/// 一次處理一批的工作，用這個把鍵接起來
const SEP: char = '\u{1}';

fn lane_of(kind: &str) -> usize {
    match kind {
        "album" | "person" | credit::KIND => MUSICBRAINZ,
        "art" => ART,
        "wiki" | "work" => WIKI,
        "lyrics" => LYRICS,
        k if k.starts_with("bgm:") => BANGUMI,
        _ => ANILIST,
    }
}

type Notify = Box<dyn Fn(Value) + Send + Sync>;

pub struct Ext {
    pub store: Store,
    net: Net,
    db: Arc<Db>,
    cache: PathBuf,
    /// 下載過的離線角色資料
    pub offline: offline::Offline,
    /// 算過的「還缺的歌」與那時的記號
    gaps: Mutex<Option<(String, Arc<Value>)>>,
    /// 正在算
    pub counting: AtomicBool,
    lanes: [Lane; 6],
    on: AtomicBool,
    /// 可以單獨關掉的來源
    bangumi: AtomicBool,
    /// 每首歌的作詞、作曲、編曲可以單獨關掉
    credits: AtomicBool,
    /// 掃描時先不做背景工作
    pub busy: Arc<Jobs>,
    listed: AtomicUsize,
    quit: AtomicBool,
    background: bool,
    notify: OnceLock<Notify>,
    /// 使用者改選的次數，以及每一筆最後一次改選是第幾次。查詢途中改選過的，查到的就不存
    picks: Mutex<(u64, HashMap<String, u64>)>,
    /// 這次執行已經整批拿過發行的演出者，以及當時比過哪些專輯
    swept: Mutex<HashMap<String, HashSet<String>>>,
}

/// 整批的工作對應到哪一種資料。
fn many(kind: &str) -> Option<&'static str> {
    match kind {
        "albums" => Some("album"),
        "people" => Some("person"),
        "wikis" => Some("wiki"),
        _ => None,
    }
}

/// 附屬的資料跟著哪一種選擇走。
fn base(kind: &str) -> &str {
    match kind {
        "wiki" | "char" | "bgm:person" => "person",
        "anime" | "bgm:work" => "work",
        "art" | "bgm:art" | credit::KIND => "album",
        k => k,
    }
}

/// 網頁用來認出「剛更新的是不是我正在看的」，不含名稱也不含路徑。
pub fn tag(kind: &str, key: &str) -> String {
    Sha1::digest(format!("{}|{key}", base(kind))).iter().take(6).map(|b| format!("{b:02x}")).collect()
}

impl Ext {
    pub fn open(library: &Path, cache: &Path, db: Arc<Db>, web: Arc<dyn Web>, pace: f64, background: bool) -> Result<Arc<Self>> {
        let store = Store::open(library)?;
        // 好幾片的套裝以前常常找不到（見 `fetch::by_rest`），留白的再查一次
        if store.meta("sets").is_none() {
            let sets = db.read(|db| crate::library::rows(db, "SELECT a.key FROM albums a JOIN x_item x ON x.kind='album' AND x.key=a.key AND x.state='none' WHERE (SELECT COUNT(DISTINCT t.disc) FROM tracks t WHERE t.album_id=a.id)>1", vec![]));
            if let Ok(sets) = sets {
                store.with(|x| sets.iter().try_for_each(|r| x.execute("UPDATE x_item SET due=1 WHERE kind='album' AND key=? AND by IS NOT 'user'", [r["key"].as_str()]).map(drop)))?;
                store.set_meta("sets", "1")?;
            }
        }
        // 以前把作品名稱切壞的（「PSYCHO-PASS」認成「YCHO-PASS」）：使用者替它選過的配對照改對的名稱再存一份，舊的留給舊版用
        if store.meta("psycho").is_none() {
            if let Ok(names) = db.read(view::moved_works) {
                store.with(|x| names.iter().try_for_each(|(old, new)| {
                    x.execute("DELETE FROM x_item WHERE kind='work' AND key=?1 AND by IS NOT 'user' AND EXISTS(SELECT 1 FROM x_item o WHERE o.kind='work' AND o.key=?2 AND o.by='user')", [new, old])?;
                    x.execute("INSERT OR IGNORE INTO x_item(kind,key,state,ref,by,data,options,at,due,tries) SELECT kind,?1,state,ref,by,data,options,at,due,tries FROM x_item WHERE kind='work' AND key=?2 AND by='user'", [new, old]).map(drop)
                }))?;
                store.set_meta("psycho", "1")?;
            }
        }
        let on = store.meta("on").as_deref() != Some("0");
        let bangumi = store.meta("bangumi").as_deref() != Some("0");
        let credits = store.meta("credits").as_deref() != Some("0");
        if !credits {
            // 還原了關著時的備份：補過的也要清掉
            store.with(credit::wipe)?;
        }
        let net = Net::new(web, pace);
        net.stop(!on);
        net.shut("bgm.tv", !bangumi);
        let me = Self { store, net, db, cache: cache.into(), offline: offline::Offline::new(library), gaps: Mutex::default(), counting: AtomicBool::new(false), lanes: Default::default(), on: AtomicBool::new(on), bangumi: AtomicBool::new(bangumi), credits: AtomicBool::new(credits), busy: Default::default(),
                        quit: AtomicBool::new(false), listed: AtomicUsize::new(0), background, notify: OnceLock::new(), picks: Default::default(), swept: Default::default() };
        // 還原了關著時的備份，或上次圖檔刪不掉：接著清完
        let _ = if bangumi { me.drop_jackets() } else { me.wipe() };
        Ok(Arc::new(me))
    }

    pub fn start(self: &Arc<Self>, notify: Notify) {
        self.listen(notify);
        self.go();
    }

    pub(crate) fn listen(&self, notify: Notify) {
        let _ = self.notify.set(notify);
    }

    pub(crate) fn go(self: &Arc<Self>) {
        for i in 0..self.lanes.len() {
            let me = Arc::downgrade(self);
            let _ = std::thread::Builder::new().name(format!("ext-{i}")).spawn(move || work(me, i));
        }
    }

    pub fn on(&self) -> bool {
        self.on.load(Ordering::SeqCst)
    }

    pub fn set_on(&self, on: bool) -> Result<()> {
        self.store.set_meta("on", if on { "1" } else { "0" })?;
        self.on.store(on, Ordering::SeqCst);
        self.net.stop(!on);
        if !on {
            self.offline.halt();
            self.lanes.iter().for_each(|l| lock(&l.urgent).clear());
        }
        self.nudge();
        Ok(())
    }

    pub fn bangumi(&self) -> bool {
        self.bangumi.load(Ordering::SeqCst)
    }

    /// 要不要用 Bangumi 補空白。關掉時，從它來的資料與圖片一次全部清掉。
    pub fn set_bangumi(&self, on: bool) -> Result<()> {
        self.store.set_meta("bangumi", if on { "1" } else { "0" })?;
        self.net.shut("bgm.tv", !on);
        {
            // 查到一半的不會在清掉之後又存進來
            let _p = lock(&self.picks);
            self.bangumi.store(on, Ordering::SeqCst);
            if !on {
                self.wipe()?;
            }
        }
        self.nudge();
        Ok(())
    }

    /// 下載 Bangumi 官方匯出的角色與聲優，在別的執行緒做，好了會通知。
    pub fn get_cast(self: &Arc<Self>) -> bool {
        if !self.on() || !self.bangumi() || !self.offline.begin() {
            return false;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let ok = me.offline.fetch(me.net.web());
            // 下載途中被關掉
            if ok && !me.bangumi() {
                let _ = me.offline.clear();
            }
            if let Some(f) = me.notify.get() {
                f(json!({"type": "ext", "kind": "cast", "tag": tag("cast", "")}));
            }
        });
        true
    }

    /// 重新對一次哪些歌是片頭曲、片尾曲、插入歌；回傳有沒有變。沒有下載過、關掉 Bangumi 時是清空。
    pub fn match_songs(&self) -> Result<bool> {
        self.offline.match_songs(self.bangumi(), &self.db, &self.store)
    }

    /// 剛開啟時要不要重新對：規則或資料換過、還原過備份才要。
    pub fn songs_due(&self) -> bool {
        !self.offline.matched(self.bangumi(), &self.db, &self.store)
    }

    /// 這首歌不屬於這部作品；`on` 是放回來。
    pub fn set_song(&self, id: i64, work: &str, on: bool) -> Result<()> {
        let song = self.db.read(|db| local::song(db, id))?.ok_or("找不到")?;
        let mut gone: Vec<(String, String)> = self.store.get("song", &song.key).and_then(|x| serde_json::from_value(x.data).ok()).unwrap_or_default();
        if on {
            gone.retain(|w| w.0 != work);
        } else if gone.iter().all(|w| w.0 != work) {
            let name = self.db.read(|db| songs::themes(db, "t.id=?", &[&id]))?.into_iter().find(|t| t.key == work).ok_or("找不到")?.full;
            gone.push((work.into(), name));
        }
        if gone.is_empty() {
            return self.store.forget("song", &song.key);
        }
        self.remember(id, &song.key);
        self.store.put("song", &song.key, &Item { state: "off".into(), by: "user".into(), data: json!(gone), ..Default::default() }).map(drop)
    }

    /// 記住使用者做過的是哪一首，之後改了歌名也找得到。
    fn remember(&self, id: i64, key: &str) {
        let key = key.to_string();
        self.db.post(move |db| local::remember(db, id, key));
    }

    fn wipe(&self) -> Result<()> {
        // 檔案刪不掉時，其他的還是要清
        let gone = self.offline.clear();
        self.store.wipe_bangumi()?;
        self.drop_jackets()?;
        gone
    }

    /// 刪掉從 Bangumi 存下、已經沒有專輯在用的圖檔。別處也在用同一張的不刪；刪不掉的（Windows 上正在讀）記著，下次再刪。
    fn drop_jackets(&self) -> Result<()> {
        let spare = self.store.spare_jackets()?;
        if spare.is_empty() {
            return Ok(());
        }
        let used: HashSet<String> = self.db.read(|db| Ok(crate::library::rows(db, "SELECT cover FROM albums UNION SELECT cover FROM x_art UNION SELECT hash FROM lb_cover
            UNION SELECT json_extract(data,'$.art.cover') FROM x_item WHERE kind='album' AND json_valid(data) UNION SELECT json_extract(data,'$.photo.cover') FROM x_item WHERE kind='wiki' AND json_valid(data)", vec![])?
            .iter().filter_map(|r| r["cover"].as_str().map(str::to_string)).collect()))?;
        for h in spare {
            // 紀錄可能是別人給的備份檔帶來的，不像圖檔代號的不能照著刪
            let named = h.len() == 20 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
            // 小張在就代表兩張都在，所以先刪小張
            let gone = |k: &str| std::fs::remove_file(self.cache.join(format!("{h}_{k}.jpg"))).map_or_else(|e| e.kind() == std::io::ErrorKind::NotFound, |()| true);
            if !named || used.contains(&h) || (gone("s") && gone("l")) {
                self.store.forget("bgm:file", &h)?;
            }
        }
        Ok(())
    }

    /// 這一條現在能不能做事。
    fn open_lane(&self, lane: usize) -> bool {
        self.on() && (lane != BANGUMI || self.bangumi())
    }

    /// 背景一共讀過幾次清單；測試用來看有沒有空轉。
    #[doc(hidden)]
    pub fn listed(&self) -> usize {
        self.listed.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.offline.halt();
        self.quit.store(true, Ordering::SeqCst);
        self.net.stop(true);
        self.nudge();
    }

    /// 音樂庫有變動，或設定改了：叫醒休息中的執行緒。
    pub fn nudge(&self) {
        self.lanes.iter().for_each(Lane::call);
    }

    fn fresh(&self, kind: &str, key: &str) -> bool {
        // 專輯換了配對（例如中間用過舊版），原來那一份就要重問
        if kind == credit::KIND && self.store.get(kind, key).zip(self.store.get("album", key)).is_some_and(|(x, a)| x.tries == 0 && (x.id != a.id || !credit::current(&x))) {
            return false;
        }
        self.store.get(kind, key).is_some_and(|x| x.due > now() && (x.state != "todo" || x.tries > 0) && !self.outdated(kind, key, &x))
    }

    /// 0.9 以前自動配的作品，照現在的規則可能不對：看到或輪到時才再問一次，不是一次全部重來。
    fn outdated(&self, kind: &str, key: &str, x: &Item) -> bool {
        base(kind) == "work" && x.tries == 0 && x.data["rule"].is_null() && self.db.read(|db| {
            Ok(match view::Kept::of(db, key)? {
                Some(k) => k.found().outdated(kind, &view::said_of_work(db, key)?),
                None => false,
            })
        }).unwrap_or(false)
    }

    /// 要求優先處理；回傳是否正在等結果。Bangumi 只是補空白，連不上的時候不讓頁面等，補到了會再更新。
    pub fn ask(&self, kind: &'static str, key: &str, arg: &str) -> bool {
        if !self.open_lane(lane_of(kind)) || key.is_empty() || self.fresh(kind, key) {
            return false;
        }
        let lane = &self.lanes[lane_of(kind)];
        let mut q = lock(&lane.urgent);
        let t = Task { kind, key: key.into(), arg: arg.into() };
        // 後來看的先做；太久以前排的就算了，背景會補
        q.retain(|x| *x != t);
        q.push_front(t);
        q.truncate(24);
        lane.wake.notify_all();
        lane_of(kind) != BANGUMI || !lane.down.load(Ordering::SeqCst)
    }

    fn done(&self, kind: &str, key: &str) {
        if let Some(f) = self.notify.get() {
            f(json!({"type": "ext", "kind": kind, "tag": tag(kind, key)}));
        }
    }

    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> std::result::Result<T, Fail> {
        self.db.read(f).map_err(Fail::Bad)
    }

    /// 從 `at` 之後使用者沒有改選過才做；做的途中也不會被改選插進來。
    fn keep(&self, at: u64, kind: &str, key: &str, f: impl FnOnce() -> Result<bool>) -> std::result::Result<bool, Fail> {
        let p = lock(&self.picks);
        if p.1.get(&tag(kind, key)).is_some_and(|n| *n > at) || (lane_of(kind) == BANGUMI && !self.bangumi()) || (kind == credit::KIND && !self.credits()) {
            return Ok(false);
        }
        Ok(f()?)
    }

    fn put(&self, at: u64, kind: &str, key: &str, x: Item) -> std::result::Result<bool, Fail> {
        self.keep(at, kind, key, || self.store.put(kind, key, &x))
    }

    // ---- 各種工作 ----

    fn run(&self, t: &Task, at: u64) -> std::result::Result<(), Fail> {
        match t.kind {
            "album" => self.album(&t.key, at),
            "art" => self.art(&t.key, at),
            credit::KIND => self.credit(&t.key, at),
            "person" => self.person(&t.key, at),
            "wiki" => self.wiki(std::slice::from_ref(&t.key), at),
            "work" | "anime" | "bgm:work" if !self.read(|db| local::work_named(db, &t.key))? => self.simple(t, at, |_| Ok(Found::No(json!([])))),
            "work" => {
                let said = self.read(|db| view::said_of_work(db, &t.key))?;
                self.simple(t, at, |net| fetch::with_or_without(&t.arg, |name| if said.staged { Ok(Found::No(json!([]))) } else { fetch::wikidata_work(net, name, said.hint()) }))
            }
            "anime" => {
                let people = self.read(|db| view::people_of_work(db, &t.key))?;
                let said = self.read(|db| view::said_of_work(db, &t.key))?;
                self.simple(t, at, |net| fetch::with_or_without(&t.arg, |name| if said.staged { Ok(Found::No(json!([]))) } else { fetch::anime(net, name, &people, said.hint()) }))
            }
            "bgm:work" => {
                let clue = self.read(|db| view::clue_of_work(db, &t.key))?;
                self.simple(t, at, |net| clue.as_ref().map_or(Ok(Found::No(json!([]))), |c| bangumi::work(net, &t.arg, c)))
            }
            "bgm:person" => match self.read(|db| local::person(db, &t.key))? {
                Some(p) => {
                    let known = self.store.get("person", &t.key).filter(|x| x.state == "ok").map(|x| bangumi::Known::of(&x.data)).unwrap_or_default();
                    self.simple(t, at, |net| bangumi::person(net, &p, &known))
                }
                None => Ok(()),
            },
            "bgm:art" => self.jacket(&t.key, at),
            "char" => match self.read(|db| local::person(db, &t.key))? {
                Some(p) => self.simple(t, at, |net| fetch::character(net, &p)),
                None => Ok(()),
            },
            "lyrics" => match self.read(|db| local::song(db, t.arg.parse().unwrap_or(-1)))? {
                Some(s) if s.key == t.key => self.simple(t, at, |net| self.lyrics(net, &s)),
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }

    fn lyrics(&self, net: &Net, s: &local::Song) -> std::result::Result<Found, Fail> {
        // 使用者選過的只更新同一筆；調過時間的也是，換掉的話調的就沒有用了
        let tuned = |id: &str| self.store.get("shift", &s.key).is_some_and(|m| m.id == id);
        let old = self.store.get("lyrics", &s.key).filter(|x| x.state == "ok");
        if let Some(x) = old.as_ref().filter(|x| x.by == "user" || tuned(&x.id)) {
            return Ok(Found::Yes(Box::new(fetch::lyrics_by_id(net, &x.id)?), true));
        }
        fetch::lyrics(net, s, old.as_ref().map(|x| x.id.as_str()))
    }

    fn simple(&self, t: &Task, at: u64, f: impl FnOnce(&Net) -> std::result::Result<Found, Fail>) -> std::result::Result<(), Fail> {
        let was = self.store.get(t.kind, &t.key).unwrap_or_default();
        let by = if was.by == "user" { "user" } else { "auto" };
        match f(&self.net)? {
            Found::Yes(mut d, _) => {
                let id = d["id"].as_str().map_or_else(|| d["id"].to_string(), str::to_string);
                d["q"] = json!(t.arg);
                if base(t.kind) == "work" {
                    d["rule"] = json!(which::RULE);
                }
                self.put(at, t.kind, &t.key, Item::ok(&id, by, *d))?;
                if matches!(t.kind, "anime" | "work") && self.read(|db| view::unmatched_work(db, &t.key))? {
                    // Bangumi 之前分不出是哪一部，或認成另一部：現在有線索，看到這一頁時再問一次
                    self.store.forget("bgm:work", &t.key)?;
                }
            }
            Found::No(o) => {
                self.put(at, t.kind, &t.key, Item::none(if base(t.kind) == "work" { json!({"q": t.arg, "rule": which::RULE}) } else { json!({"q": t.arg}) }, o))?;
                if matches!(t.kind, "anime" | "work") && was.state == "ok" {
                    // 以前認錯的：Bangumi 那時是照它找的
                    self.store.forget("bgm:work", &t.key)?;
                }
                if t.kind == "work" {
                    self.lanes[BANGUMI].call();
                }
            }
        }
        self.done(t.kind, &t.key);
        Ok(())
    }

    fn album(&self, key: &str, at: u64) -> std::result::Result<(), Fail> {
        let Some(a) = self.read(|db| local::album(db, key))? else { return Ok(()) };
        let old = self.store.get("album", key).filter(|x| x.state == "ok");
        let picked = old.as_ref().filter(|x| x.by == "user").map(|x| x.id.clone());
        let known = picked.map(|x| (x, "user")).or(a.mbid.clone().map(|x| (x, "tag")));
        let (mut found, mut kept) = (None, None);
        if let Some((id, by)) = known {
            match fetch::release(&self.net, &id) {
                Ok(r) => found = Some((r, true, by)),
                Err(Fail::Missing) if by == "tag" => {}
                Err(e) => return Err(e),
            }
        }
        // 以前自動配到的先看同一張，還對就留著：重新找只看得到最前面幾筆，同名的很多時找不回來
        if let Some(x) = old.filter(|x| x.by == "auto" && found.is_none()) {
            if let Some(r) = fetch::none_if_missing(fetch::release(&self.net, &x.id))? {
                let v = judge::album(&a, &r);
                if v.ok {
                    found = Some((r, v.edition, "auto"));
                } else if v.unsure && x.data["edition"] != true {
                    kept = Some((r, false, "auto"));
                }
            }
        }
        if found.is_none() {
            match fetch::find_release(&self.net, &a)? {
                Found::Yes(r, edition) => found = Some((*r, edition, "auto")),
                // 看不出原來的有錯，又找不到更確定的，就維持原來的
                Found::No(_) if kept.is_some() => found = kept,
                Found::No(o) => return self.no_album(key, o, at),
            }
        }
        let Some((r, edition, by)) = found else { return Ok(()) };
        if self.save_album(&a, &r, edition, by, at)? && !a.cover {
            self.ask("art", key, "");
        }
        Ok(())
    }

    fn no_album(&self, key: &str, options: Value, at: u64) -> std::result::Result<(), Fail> {
        self.keep(at, "album", key, || {
            let new = self.store.put("album", key, &Item::none(Value::Null, options))?;
            if new {
                self.store.set_hints(key, &[])?;
                self.store.set_art(key, None)?;
                self.store.forget("art", key)?;
                self.store.forget(credit::KIND, key)?;
            }
            Ok(new)
        })?;
        self.done("album", key);
        self.coverless(key);
        Ok(())
    }

    /// 這張專輯還是沒有封面：讓 Bangumi 那條接著找。
    fn coverless(&self, key: &str) {
        if self.read(|db| db.query_row("SELECT EXISTS(SELECT 1 FROM albums WHERE key=? AND cover IS NULL)", [key], |r| r.get(0)).map_err(|e| e.to_string())).unwrap_or(false) {
            self.lanes[BANGUMI].call();
        }
    }

    /// 回傳有沒有存；查詢途中使用者改了選擇就不存。
    fn save_album(&self, a: &judge::Album, r: &Value, edition: bool, by: &str, at: u64) -> std::result::Result<bool, Fail> {
        let (key, id) = (a.key.as_str(), r["id"].as_str().unwrap_or_default());
        let (mut data, hints) = (fetch::release_data(r, edition), fetch::hints(a, r));
        let stored = self.keep(at, "album", key, || {
            let old = self.store.get("album", key).filter(|x| x.id == id);
            let same = old.is_some();
            if let Some(x) = old.filter(|x| x.data["art"].is_object()) {
                data["art"] = x.data["art"].clone();
            }
            let new = self.store.put("album", key, &Item::ok(id, by, data))?;
            if new {
                self.store.set_hints(key, &hints)?;
                if !same {
                    self.store.set_art(key, None)?;
                    self.store.forget("art", key)?;
                }
                if !a.cover {
                    self.store.want("art", key)?;
                }
                // 同一個回應裡就有每一首的作者，不必另外問
                if self.credits() {
                    self.store.put(credit::KIND, key, &credit::item(id, r))?;
                }
            }
            Ok(new)
        })?;
        if stored {
            self.done("album", key);
            self.lanes[ART].call();
        }
        Ok(stored)
    }

    /// 封面有自己的執行緒與次數，沒抓到不必重查整張專輯，也不會被別的網站拖住。
    fn art(&self, key: &str, at: u64) -> std::result::Result<(), Fail> {
        let x = self.store.get("album", key).filter(|x| x.state == "ok");
        let wanted = self.read(|db| local::album(db, key))?.is_some_and(|a| !a.cover);
        let Some(x) = x.filter(|_| wanted) else {
            self.put(at, "art", key, Item::none(Value::Null, Value::Null))?;
            return Ok(());
        };
        let got = fetch::front(&self.net, &x.id, &x.data, &self.cache)?;
        self.keep(at, "album", key, || {
            // 抓的時候專輯可能剛好更新過；換成別張的就不能用
            let Some(mut now) = self.store.get("album", key).filter(|n| n.state == "ok" && n.id == x.id) else { return Ok(false) };
            let Some((h, page)) = got else { return self.store.put("art", key, &Item::none(Value::Null, Value::Null)) };
            now.data["art"] = json!({"cover": h, "page": page});
            // 只補上封面，下次更新的時間不變
            let new = self.store.put("album", key, &now)?;
            if new {
                self.store.set_art(key, Some(&h))?;
                self.store.put("art", key, &Item::ok(&x.id, "auto", Value::Null))?;
            }
            Ok(new)
        })?;
        self.done("art", key);
        self.coverless(key);
        Ok(())
    }

    /// 封面庫沒有的，再看 Bangumi 有沒有。
    fn jacket(&self, key: &str, at: u64) -> std::result::Result<(), Fail> {
        let a = self.read(|db| local::album(db, key))?.filter(|a| !a.cover);
        let found = a.map(|a| bangumi::jacket(&self.net, &a)).transpose()?.flatten();
        let image = found.as_ref().map(|j| fetch::none_if_missing(self.net.fetch(&j.image, None, fetch::IMAGE))).transpose()?.flatten();
        self.keep(at, "bgm:art", key, || {
            // 確定要存才寫圖檔。先記下檔名，寫到一半程式結束了也清得掉
            if let Some(b) = &image {
                self.store.put("bgm:file", &crate::tags::image_name(b), &Item::ok("", "auto", Value::Null))?;
            }
            let cover = image.and_then(|b| crate::tags::outside_image(&b, &self.cache)).zip(found);
            let new = self.store.put_jacket(key, &match cover {
                Some((h, j)) => Item::ok(&j.id, "auto", json!({"cover": h, "page": j.page})),
                None => Item::none(Value::Null, Value::Null),
            })?;
            let _ = self.drop_jackets();
            Ok(new)
        })?;
        self.done("bgm:art", key);
        Ok(())
    }

    fn person(&self, key: &str, at: u64) -> std::result::Result<(), Fail> {
        let Some(p) = self.read(|db| local::person(db, key))? else { return Ok(()) };
        let old = self.store.get("person", key);
        let picked = old.filter(|x| x.by == "user" && x.state == "ok").map(|x| x.id);
        let known = picked.map(|x| (x, "user")).or(p.mbid.clone().map(|x| (x, "tag"))).or_else(|| self.store.hint(key).map(|x| (x, "release")));
        let mut found = None;
        if let Some((id, by)) = known {
            match fetch::artist(&self.net, &id) {
                Ok(a) if by != "tag" || self.read(|db| local::is_mine(db, &p, &a))? => found = Some((a, by)),
                Ok(_) => {}
                Err(Fail::Missing) if by != "user" => {}
                Err(e) => return Err(e),
            }
        }
        if found.is_none() {
            match fetch::find_artist(&self.net, &p)? {
                Found::Yes(a, _) => found = Some((*a, "auto")),
                Found::No(o) => return self.no_person(key, o, at),
            }
        }
        let Some((a, by)) = found else { return Ok(()) };
        self.save_person(key, &a, by, false, at)
    }

    fn no_person(&self, key: &str, options: Value, at: u64) -> std::result::Result<(), Fail> {
        self.keep(at, "person", key, || {
            let new = self.store.put("person", key, &Item::none(Value::Null, options))?;
            if new {
                self.store.forget("wiki", key)?;
            }
            Ok(new)
        })?;
        self.done("person", key);
        Ok(())
    }

    /// `brief` 是整批查到的，沒有團體與關係：先用著，看到這一頁或其他都查完時再補齊。
    fn save_person(&self, key: &str, a: &Value, by: &str, brief: bool, at: u64) -> std::result::Result<(), Fail> {
        let id = a["id"].as_str().unwrap_or_default().to_string();
        // 接著查簡介與照片；換了對應的人就重來
        let q = fetch::qid(a).unwrap_or_default();
        let mut again = false;
        let stored = self.keep(at, "person", key, || {
            let mut x = Item::ok(&id, by, fetch::artist_data(a));
            if brief {
                x.due = 1.0;
            }
            let new = self.store.put("person", key, &x)?;
            again = new && !self.store.get("wiki", key).is_some_and(|w| w.data["mbid"] == json!(id) && (q.is_empty() || w.id == q));
            if again {
                self.store.put("wiki", key, &Item { state: "todo".into(), id: q, by: "auto".into(), data: json!({"mbid": id}), due: 1.0, ..Default::default() })?;
            }
            Ok(new)
        })?;
        if !stored {
            return Ok(());
        }
        if again {
            self.lanes[WIKI].call();
            // 多知道幾種寫法，以前沒找到的歌詞可能找得到
            self.store.retry_lyrics(key).map_err(Fail::Bad)?;
        }
        self.done("person", key);
        Ok(())
    }

    /// 一次處理好幾個人，節省 Wikimedia 的額度。
    fn wiki(&self, keys: &[String], at: u64) -> std::result::Result<(), Fail> {
        let mut list: Vec<(String, String, String)> = keys.iter().filter_map(|k| self.store.get("wiki", k).map(|w| (k.clone(), w.data["mbid"].as_str().unwrap_or_default().to_string(), w.id))).collect();
        let unknown: Vec<String> = list.iter().filter(|x| !fetch::is_qid(&x.2) && !x.1.is_empty()).map(|x| x.1.clone()).collect();
        if !unknown.is_empty() {
            let got = fetch::wikidata_ids(&self.net, &unknown)?;
            for x in list.iter_mut().filter(|x| unknown.contains(&x.1)) {
                x.2 = got.get(&x.1).cloned().unwrap_or_default();
            }
        }
        let mut qids: Vec<String> = list.iter().map(|x| x.2.clone()).filter(|q| fetch::is_qid(q)).collect();
        qids.sort();
        qids.dedup();
        let got = if qids.is_empty() { Default::default() } else { fetch::wiki(&self.net, &qids, &self.cache)? };
        for (key, mbid, q) in list {
            // 查詢途中使用者可能改成別的人
            if self.store.get("person", &key).is_none_or(|p| p.id != mbid) {
                continue;
            }
            match got.get(&q) {
                Some(d) => {
                    let mut d = d.clone();
                    d["mbid"] = json!(mbid);
                    let mut x = Item::ok(&q, "auto", d);
                    // 照片的網站剛好不通：簡介先存，照片過幾個小時再補
                    if x.data.as_object_mut().is_some_and(|o| o.remove("later").is_some()) {
                        x.due = now() + 6.0 * 3600.0;
                    }
                    self.put(at, "wiki", &key, x)?;
                }
                None => drop(self.put(at, "wiki", &key, Item::none(json!({"mbid": mbid}), Value::Null))?),
            }
            self.done("wiki", &key);
        }
        Ok(())
    }

    // ---- 背景 ----

    /// 下一批背景工作。AniList 只在正在看的時候查，不整批抓。
    fn batch(&self, lane: usize, round: usize) -> Result<Vec<Task>> {
        let task = |kind, key: String, arg: String| Task { kind, key, arg };
        self.db.read(|db| {
            let keys = |sql: &str| -> Result<Vec<String>> {
                let mut q = db.prepare_cached(sql).map_err(|e| e.to_string())?;
                let r = q.query_map([now()], |r| r.get(0)).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>();
                r.map_err(|e| e.to_string())
            };
            Ok(match lane {
                MUSICBRAINZ => {
                    let join = |kind, l: Vec<String>| vec![task(kind, l.join(&SEP.to_string()), String::new())];
                    // 之前整批查出過兩次問題的單獨查，免得一筆壞的拖住同一批
                    let split = |kind, one: &'static str, l: Vec<String>| -> Result<Vec<Task>> {
                        let (mut bulk, mut out) = (Vec::new(), Vec::new());
                        for k in l {
                            if store::get(db, one, &k)?.is_some_and(|x| x.tries > 1) { out.push(task(one, k, String::new())) } else { bulk.push(k) }
                        }
                        if !bulk.is_empty() {
                            out.extend(join(kind, bulk));
                        }
                        Ok(out)
                    };
                    let people = |hinted: bool| keys(&format!("SELECT p.key FROM people p LEFT JOIN x_item x ON x.kind='person' AND x.key=p.key WHERE p.n>0 AND p.is_char=0 AND (x.key IS NULL OR (x.due<?1 AND x.state<>'ok')){}
                        ORDER BY x.key IS NOT NULL, p.n DESC, p.id LIMIT 60", if hinted { " AND p.key IN (SELECT key FROM x_hint)" } else { "" }));
                    // 專輯對上之後才知道的人直接用編號查；只有名字的人等專輯都查過再說，比較準也比較省
                    if round % 2 == 1 {
                        let p = people(true)?;
                        if !p.is_empty() {
                            return split("people", "person", p);
                        }
                    }
                    let a = keys("SELECT a.key FROM albums a LEFT JOIN x_item x ON x.kind='album' AND x.key=a.key WHERE a.n>0 AND (x.key IS NULL OR x.due<?1)
                        ORDER BY x.key IS NOT NULL, a.id IN (SELECT t.album_id FROM tracks t JOIN plays p ON p.path=t.path UNION SELECT t.album_id FROM tracks t JOIN likes l ON l.path=t.path) DESC, a.added DESC, a.id LIMIT 40")?;
                    if !a.is_empty() {
                        return split("albums", "album", a);
                    }
                    let p = people(false)?;
                    if !p.is_empty() {
                        return split("people", "person", p);
                    }
                    // 以前配好的專輯，每一首是誰寫的一張一張補問
                    let c = if self.credits() { Self::credits_due(db)? } else { Vec::new() };
                    if !c.is_empty() {
                        return Ok(c.into_iter().map(|k| task(credit::KIND, k, String::new())).collect());
                    }
                    // 最後補齊整批查到的人的團體與關係，以及太久沒更新的
                    keys("SELECT p.key FROM people p JOIN x_item x ON x.kind='person' AND x.key=p.key WHERE p.n>0 AND p.is_char=0 AND x.due<?1 ORDER BY p.n DESC, p.id LIMIT 24")?
                        .into_iter().map(|k| task("person", k, String::new())).collect()
                }
                ART => keys("SELECT key FROM x_item WHERE kind='art' AND due<?1 ORDER BY due LIMIT 12")?.into_iter().map(|k| task("art", k, String::new())).collect(),
                WIKI => {
                    // 整批交給 `wiki` 一起查，一次查
                    let k = keys("SELECT x.key FROM x_item x WHERE x.kind='wiki' AND x.due<?1 ORDER BY x.ref='', x.at LIMIT 20")?;
                    if !k.is_empty() {
                        return Ok(vec![task("wikis", k.join(&SEP.to_string()), String::new())]);
                    }
                    let mut out = Vec::new();
                    for (key, name, said) in view::said_of_works(db)? {
                        if out.len() >= 10 {
                            break;
                        }
                        if store::get(db, "work", &key)?.is_none_or(|x| x.due < now()) || view::Kept::of(db, &key)?.is_some_and(|x| x.found().outdated("work", &said)) {
                            out.push(task("work", key, name));
                        }
                    }
                    out
                }
                LYRICS => {
                    // 只補聽過和最愛的，其他的播放時再查。搬來的最愛也是：一次就是幾千首，不能整批送出去
                    let mut q = db.prepare_cached("SELECT t.id FROM tracks t WHERE t.path IN (SELECT path FROM likes l WHERE NOT EXISTS(SELECT 1 FROM pl_given g WHERE g.path=l.path AND g.at=l.at) UNION SELECT path FROM plays) ORDER BY t.id DESC").map_err(|e| e.to_string())?;
                    let all: Vec<i64> = q.query_map([], |r| r.get(0)).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>().map_err(|e| e.to_string())?;
                    let mut out = Vec::new();
                    for id in all {
                        if out.len() >= 20 {
                            break;
                        }
                        if let Some(s) = local::song(db, id)? {
                            if store::get(db, "lyrics", &s.key)?.is_none_or(|x| x.due < now()) {
                                out.push(task("lyrics", s.key, id.to_string()));
                            }
                        }
                    }
                    out
                }
                // 介紹只在看到那一頁時才查；背景只補專輯牆缺的封面，與總覽裡認不出種類、年份的作品
                BANGUMI if self.bangumi() => {
                    let art = keys("SELECT a.key FROM albums a JOIN x_item x ON x.kind='album' AND x.key=a.key LEFT JOIN x_item b ON b.kind='bgm:art' AND b.key=a.key
                        WHERE a.n>0 AND a.cover IS NULL AND (b.key IS NULL OR b.due<?1) AND x.by IS NOT 'user'
                        AND (x.state='none' OR (x.state='ok' AND EXISTS(SELECT 1 FROM x_item r WHERE r.kind='art' AND r.key=a.key AND r.state='none'))) ORDER BY a.added DESC,a.id LIMIT 10")?;
                    let mut out: Vec<Task> = art.into_iter().map(|k| task("bgm:art", k, String::new())).collect();
                    if out.is_empty() {
                        for (key, name, said) in view::said_of_works(db)? {
                            if out.len() >= 10 {
                                break;
                            }
                            let Some(x) = view::Kept::of(db, &key)? else { continue };
                            let x = x.found();
                            // 只有名稱相同、不確定是哪一部的也問
                            if x.work.is_some_and(|w| w.state != "todo") && !said.staged && x.settle(&key, &said).doubt && (x.bangumi.is_none_or(|b| b.due < now()) || x.outdated("bgm:work", &said)) {
                                out.push(task("bgm:work", key, name));
                            }
                        }
                    }
                    out
                }
                _ => Vec::new(),
            })
        })
    }

    fn step(&self, t: &Task) -> std::result::Result<(), Fail> {
        let kind = many(t.kind).unwrap_or(t.kind);
        let keys: Vec<String> = if many(t.kind).is_some() { t.key.split(SEP).map(str::to_string).collect() } else { vec![t.key.clone()] };
        let at = lock(&self.picks).0;
        let r = steady::attempt("線上資料", || match t.kind {
            "wikis" => self.wiki(&keys, at),
            "albums" => self.albums(&keys, at),
            "people" => self.people(&keys, at),
            _ => self.run(t, at),
        }).unwrap_or_else(|| Err(Fail::Bad(steady::BROKE.into())));
        match &r {
            // 不是這筆資料的問題，不記在它頭上
            Ok(()) | Err(Fail::Offline(_) | Fail::Hold(_) | Fail::Stopped) => {}
            Err(e) => {
                if !matches!(e, Fail::Busy) {
                    crate::log(&format!("外部資料 {kind}：{e}"));
                }
                for k in keys.iter().filter(|k| many(t.kind).is_none() || !self.fresh(kind, k)) {
                    let _ = self.keep(at, kind, k, || self.store.later(kind, k, matches!(e, Fail::Busy)).map(|()| true));
                    self.done(kind, k);
                }
                if kind == "art" {
                    return Ok(());
                }
            }
        }
        r
    }

    /// 正在看的先做；整批的工作做到一半時也會插隊。
    fn urgent(&self, lane: usize) {
        while self.on() {
            let Some(t) = lock(&self.lanes[lane].urgent).pop_front() else { return };
            if self.fresh(t.kind, &t.key) {
                continue;
            }
            match self.step(&t) {
                Err(Fail::Hold(d)) if d <= Duration::from_secs(30) => return self.requeue(lane, t),
                Err(_) => return,
                Ok(()) => {}
            }
        }
    }

    /// 只是對方剛好忙線：排回去再試，除非又有新的同一筆。
    fn requeue(&self, lane: usize, t: Task) {
        let mut q = lock(&self.lanes[lane].urgent);
        if !q.contains(&t) && q.len() < 24 {
            q.push_back(t);
        }
    }
}

/// 沒事做的時候休息多久。`paused` 是這一輪判斷時的結果：等待的時間可能剛好在判斷之後才到，
/// 那也只是短短休息一下就接著做，不能當成沒事可做。
fn nap(paused: bool, pause: Option<Instant>, now: Instant) -> Duration {
    match pause {
        Some(p) if paused => p.saturating_duration_since(now).max(Duration::from_millis(50)),
        _ => Duration::from_secs(300),
    }
}

fn work(me: Weak<Ext>, lane: usize) {
    let mut batch: VecDeque<Task> = VecDeque::new();
    let (mut round, mut misses) = (0usize, 0u32);
    // 這一批有沒有真的做到事，以及連續幾批都沒有
    let (mut done, mut idle) = (true, 0u32);
    let mut pause: Option<Instant> = None;
    loop {
        let Some(x) = me.upgrade() else { return };
        if x.quit.load(Ordering::SeqCst) {
            return;
        }
        let l = &x.lanes[lane];
        let calls = l.calls.load(Ordering::SeqCst);
        let paused = pause.is_some_and(|p| p > Instant::now());
        let (mut task, mut watched) = (None, false);
        if x.open_lane(lane) {
            // 連不上時，正在看的每次仍試一下，但不要一直試
            task = lock(&l.urgent).pop_front().filter(|t| !x.fresh(t.kind, &t.key));
            watched = task.is_some();
            if task.is_none() && !paused && x.background && !x.busy.any() && lock(&l.urgent).is_empty() {
                if batch.is_empty() {
                    x.listed.fetch_add(1, Ordering::Relaxed);
                    match steady::attempt("線上資料", || x.batch(lane, round)).unwrap_or_else(|| Err(steady::BROKE.into())) {
                        Ok(b) => batch = b.into(),
                        Err(e) => {
                            crate::log(&format!("外部資料的清單讀不到：{e}"));
                            pause = Some(Instant::now() + Duration::from_secs(10));
                            continue;
                        }
                    }
                    round += 1;
                    // 列出來的全都說是新的，表示兩邊的條件對不上：歇一下，不能一直空轉
                    idle = if done || batch.is_empty() { 0 } else { idle + 1 };
                    done = false;
                    if idle > 1 {
                        batch.clear();
                        pause = Some(Instant::now() + Duration::from_secs(60));
                        continue;
                    }
                }
                let some = !batch.is_empty();
                task = batch.pop_front().filter(|t| many(t.kind).is_some() || !x.fresh(t.kind, &t.key));
                done |= task.is_some();
                // 這一筆剛好已經做過了；整批做完也要再看一次還有沒有，不能就去休息
                if task.is_none() && some {
                    continue;
                }
            }
        } else {
            batch.clear();
            lock(&l.urgent).clear();
        }
        let Some(t) = task else {
            let q = lock(&l.urgent);
            if q.is_empty() && !x.quit.load(Ordering::SeqCst) && l.calls.load(Ordering::SeqCst) == calls {
                drop(l.wake.wait_timeout(q, nap(paused, pause, Instant::now())));
            }
            continue;
        };
        let r = x.step(&t);
        if !matches!(r, Err(Fail::Stopped)) {
            let down = matches!(r, Err(Fail::Offline(_) | Fail::Hold(_) | Fail::Busy));
            if !l.down.swap(down, Ordering::SeqCst) && down && lane == BANGUMI {
                // 剛開始連不上：正在等的頁面重讀一次，就知道不必等
                x.done(t.kind, &t.key);
            }
        }
        match r {
            Err(Fail::Offline(e)) => {
                if misses == 0 {
                    crate::log(&format!("連不上外部網站：{e}"));
                }
                misses += 1;
                pause = Some(Instant::now() + Duration::from_secs((15u64 << misses.min(6)).min(600)));
            }
            Err(Fail::Hold(d)) => {
                // 等一下還要做同一件事
                if !watched {
                    batch.push_front(t);
                } else if d <= Duration::from_secs(30) {
                    x.requeue(lane, t);
                }
                pause = Some(Instant::now() + d);
            }
            Err(Fail::Busy) => pause = Some(Instant::now() + Duration::from_secs(30)),
            Err(Fail::Stopped) => std::thread::sleep(Duration::from_millis(20)),
            _ => (misses, pause) = (0, None),
        }
    }
}

/// 使用者可以改選的種類。
pub fn pickable(kind: &str) -> Option<&'static str> {
    ["album", "person", "lyrics", "work"].into_iter().find(|k| *k == kind)
}

impl Ext {
    fn target(&self, kind: &str, id: &str) -> Result<Option<(String, String)>> {
        let n = id.parse().unwrap_or(-1);
        self.db.read(|db| Ok(match kind {
            "album" => local::album(db, &local::album_key(db, n)?.unwrap_or_default())?.map(|a| (a.key, format!("{} {}", a.title, a.artist))),
            "person" => local::person_key(db, n)?.map(|p| (p.0, String::new())),
            "lyrics" => local::song(db, n)?.map(|s| (s.key, s.title)),
            "work" => view::work_names(db)?.into_iter().find(|w| w.0 == id),
            _ => None,
        }))
    }

    /// 候選清單；`q` 是使用者自己輸入的關鍵字。
    pub fn options(&self, kind: &str, id: &str, q: &str) -> Result<Value> {
        let Some((key, _)) = self.target(kind, id)? else { return Err("找不到".into()) };
        let x = self.store.get(kind, &key);
        let q = q.trim();
        let list = if q.is_empty() {
            x.as_ref().map(|x| x.options.clone()).filter(Value::is_array).unwrap_or(json!([]))
        } else if !self.on() {
            return Err("線上資料已關閉".into());
        } else {
            match kind {
                "album" => fetch::release_search(&self.net, q),
                "person" => fetch::artist_search(&self.net, q),
                "lyrics" => fetch::lyrics_search(&self.net, q),
                _ => Ok(json!([])),
            }.map_err(|e| e.to_string())?
        };
        Ok(json!({"state": x.as_ref().map(|x| x.state.clone()), "by": x.as_ref().map(|x| x.by.clone()), "ref": x.map(|x| x.id), "list": list}))
    }

    /// 使用者的選擇：外部編號、`none`（不要配對）或 `auto`（重新自動配對）。
    pub fn pick(&self, kind: &str, id: &str, to: &str) -> Result<()> {
        let kind = pickable(kind).ok_or("不能選擇這一種")?;
        let (key, name) = self.target(kind, id)?.ok_or("找不到")?;
        let valid = match kind {
            "album" | "person" => local::is_mbid(to),
            "lyrics" => !to.is_empty() && to.len() < 16 && to.bytes().all(|b| b.is_ascii_digit()),
            _ => false,
        };
        let mut picks = lock(&self.picks);
        picks.0 += 1;
        let n = picks.0;
        picks.1.insert(tag(kind, &key), n);
        let clear = || -> Result<()> {
            match kind {
                "album" => self.store.set_hints(&key, &[]).and_then(|_| self.store.forget("bgm:art", &key)).and_then(|_| self.store.forget(credit::KIND, &key)).and_then(|_| self.store.set_art(&key, None)).and_then(|_| self.store.forget("art", &key)),
                "person" => ["wiki", "char", "bgm:person"].iter().try_for_each(|k| self.store.forget(k, &key)),
                "work" => ["anime", "bgm:work"].iter().try_for_each(|k| self.store.forget(k, &key)),
                _ => Ok(()),
            }
        };
        let choice = |state: &str, id: &str, due: f64| Item { state: state.into(), id: id.into(), by: "user".into(), due, ..Default::default() };
        match to {
            "none" => {
                clear()?;
                self.store.put(kind, &key, &choice("off", "", 0.0))?;
            }
            "auto" => {
                clear()?;
                self.store.forget(kind, &key)?;
            }
            _ if valid => {
                clear()?;
                self.store.put(kind, &key, &choice("ok", to, 1.0))?;
            }
            _ => return Err("編號不正確".into()),
        }
        if kind == "album" {
            let _ = self.drop_jackets();
        }
        drop(picks);
        if let ("lyrics", Ok(n)) = (kind, id.parse()) {
            self.remember(n, &key);
        }
        if to != "none" {
            self.ask(kind, &key, if kind == "lyrics" { id } else { &name });
        }
        self.done(kind, &key);
        Ok(())
    }

    pub fn status(&self) -> Result<Value> {
        self.db.read(|db| {
            let mut r = crate::library::rows(db, "SELECT (SELECT COUNT(*) FROM albums WHERE n>0) albums, (SELECT COUNT(*) FROM albums a JOIN x_item x ON x.kind='album' AND x.key=a.key WHERE a.n>0 AND x.state<>'todo') albums_done,
                (SELECT COUNT(*) FROM people WHERE n>0 AND is_char=0) people, (SELECT COUNT(*) FROM people p JOIN x_item x ON x.kind='person' AND x.key=p.key WHERE p.n>0 AND p.is_char=0 AND x.state<>'todo') people_done", vec![])?.remove(0);
            r["on"] = json!(self.on());
            r["bangumi"] = json!(self.bangumi());
            r["credits"] = json!(self.credits());
            r["cast"] = self.offline.status();
            Ok(r)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_that_just_ended_is_not_a_long_rest() {
        let now = Instant::now();
        assert_eq!(nap(true, Some(now), now + Duration::from_millis(1)), Duration::from_millis(50));
        assert_eq!(nap(true, Some(now + Duration::from_secs(9)), now), Duration::from_secs(9));
        // 早就等完了，現在是真的沒事做
        assert_eq!(nap(false, Some(now), now + Duration::from_secs(1)), Duration::from_secs(300));
        assert_eq!(nap(false, None, now), Duration::from_secs(300));
    }
}
