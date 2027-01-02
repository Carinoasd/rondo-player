//! 讓 `files` 跟上硬碟：整個掃描，或只看有變動的路徑。
//!
//! 這裡最重要的是「不見了」要很有把握才算數：
//! - 所在的資料夾確實列得出來、裡面沒有這個檔案，才算不見；讀不到的一律當作不知道。
//! - 整個音樂資料夾都空了，或一次少掉一大部分，先留著等使用者確認。
//! - 拿掉的檔案記在 `lb_gone`，同一個檔案再出現時接回原本的編號、加入時間與紀錄。
//!
//! 移動或改名的檔案靠大小、時間、檔名與 tag 認出來；有兩種可能時不猜。
use crate::browse::genres;
use crate::cover::{Disk, Hunted, Places};
use crate::cue;
use crate::index;
use crate::library::{self as lib, dumps, junction, load_tags, mtime, normpath, open, within, Progress, Result, Summary};
use crate::renamed::{self, Renamed};
use crate::share::Line;
use crate::tags;
use crate::text::norm;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use unicode_normalization::UnicodeNormalization;
use serde_json::{json, Map, Value};
use std::collections::{hash_map::Entry, BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, LazyLock};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

const DAY: f64 = 86400.0;
/// 複製到別種檔案系統時，時間可能只準到兩秒。
const NEAR: f64 = 2.0;

pub struct Options<'a> {
    pub progress: Progress<'a>,
    pub workers: Option<usize>,
    /// 使用者確認過：少掉的就是刪掉了
    pub confirm: bool,
    /// 沒有變動也要重建索引（使用者按了重新掃描）
    pub rebuild: bool,
    pub stop: &'a AtomicBool,
    /// 還沒寫完、之後會再看的檔案，這次當作沒看到
    pub skip: &'a (dyn Fn(&str) -> bool + Sync),
}

static GO: AtomicBool = AtomicBool::new(false);

impl Default for Options<'_> {
    fn default() -> Self {
        Self { progress: &|_, _, _| (), workers: None, confirm: false, rebuild: false, stop: &GO, skip: &|_| false }
    }
}

impl Options<'_> {
    fn threads(&self) -> usize {
        self.workers.unwrap_or((std::thread::available_parallelism().map_or(4, |n| n.get()) / 2).clamp(2, 8))
    }

    /// 要讀這些檔案時用幾個。全在網路上的多開一些：大部分時間在等來回，不是在讀硬碟。
    fn threads_for<'a>(&self, line: &Line, list: impl Iterator<Item = &'a str>) -> usize {
        if self.workers.is_none() && line.far(list) { 8 } else { self.threads() }
    }

    /// 這個路徑或它的上層剛有變動、之後會再看：現在不能當成不見了，不然改名的檔案會認到別的複本上。
    fn later(&self, p: &str) -> bool {
        Path::new(cue::real(p)).ancestors().filter_map(Path::to_str).any(|a| (self.skip)(a))
    }

    fn check(&self) -> Result<()> {
        if self.stop.load(Ordering::SeqCst) { Err("已停止".into()) } else { Ok(()) }
    }
}

/// 用多個執行緒處理，結果依原本的順序交給 `each`。
pub(crate) fn ordered<T: Sync, U: Send>(items: &[T], workers: usize, stop: &AtomicBool, work: impl Fn(&T) -> U + Sync, mut each: impl FnMut(usize, U) -> Result<()>) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(256);
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers.min(items.len()) {
            let (tx, next, work) = (tx.clone(), &next, &work);
            s.spawn(move || {
                while let Some((i, item)) = { let i = next.fetch_add(1, Ordering::Relaxed); items.get(i).map(|x| (i, x)) } {
                    if stop.load(Ordering::Relaxed) || tx.send((i, work(item))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let (mut waiting, mut want) = (BTreeMap::new(), 0);
        for (i, u) in rx {
            waiting.insert(i, u);
            while let Some(u) = waiting.remove(&want) {
                each(want, u)?;
                want += 1;
            }
        }
        if want < items.len() { Err("已停止".into()) } else { Ok(()) }
    })
}

// ---------- 走訪 ----------

#[derive(Clone, Debug)]
pub(crate) struct Found {
    pub path: String,
    mtime: f64,
    size: i64,
}

fn found(path: &Path, meta: &fs::Metadata) -> Option<Found> {
    // 檔名不是合法 Unicode 的檔案無法存進資料庫
    Some(Found { path: path.to_str().map(normpath)?, mtime: mtime(meta), size: meta.len() as i64 })
}

/// 走訪時順便記下的事。
#[derive(Default)]
pub(crate) struct Trip {
    /// 讀不到的資料夾或檔案：底下原有的歌不能當成被刪
    bad: Vec<String>,
    /// 掛載成資料夾的磁碟：監看要另外進去
    mounts: Vec<String>,
    /// 走到一半整個不在了的最上層。只是在 `bad` 裡的不算：那可能只是最上層有一個檔案打不開
    off: Vec<String>,
}

impl Trip {
    fn miss(&mut self, p: &Path) {
        // 磁碟最上層一定有系統自己的、讀不到的資料夾
        const OWN: &[&str] = if cfg!(target_os = "macos") {
            &["System Volume Information", "$RECYCLE.BIN", ".Trashes", ".Spotlight-V100", ".DocumentRevisions-V100", ".TemporaryItems", ".fseventsd"]
        } else {
            &["System Volume Information", "$RECYCLE.BIN"]
        };
        if !p.components().any(|c| OWN.iter().any(|s| c.as_os_str().eq_ignore_ascii_case(s))) {
            self.bad.push(show(p));
        }
    }
}

fn show(p: &Path) -> String {
    normpath(&p.to_string_lossy())
}

/// 走訪順序與 Python 版相同，兩版在同一個資料夾會得到相同的編號。
/// 每個資料夾交出一次音檔與 CUE；`each` 回傳 false 表示這個資料夾沒看清楚。`deep` 為否時不進子資料夾。
pub(crate) fn walk(root: &str, deep: bool, trip: &mut Trip, stop: &AtomicBool, mut each: impl FnMut(&str, Vec<Found>, Vec<Found>) -> bool) {
    let mut stack = vec![PathBuf::from(root)];
    // 讀不到時先看最上層還在不在：斷線的網路資料夾每問一次都可能卡二十幾秒，不能一層一層問下去
    let dropped = |trip: &mut Trip| {
        let off = !Path::new(root).is_dir();
        if off {
            trip.bad.retain(|b| !within(b, root));
            trip.bad.push(root.into());
            trip.off.push(root.into());
        }
        off
    };
    while let Some(dir) = stack.pop() {
        // 沒走完的不能拿去判斷什麼不見了；呼叫的人看到停止就整批放棄
        if stop.load(Ordering::Relaxed) {
            return trip.bad.push(root.into());
        }
        let Ok(list) = fs::read_dir(&dir) else {
            trip.miss(&dir);
            if dropped(trip) { return } else { continue }
        };
        let (mut audio, mut cues, mut odd, mut cut) = (Vec::new(), Vec::new(), false, false);
        for e in list {
            // 列到一半出錯（磁碟被拔掉），這個資料夾就不算看完
            let Ok(e) = e else { cut = true; break };
            let Ok(kind) = e.file_type() else { trip.miss(&e.path()); continue };
            let mount = !kind.is_dir() && junction(&e.path(), kind);
            if (kind.is_dir() || mount) && !deep {
                continue;
            }
            if mount {
                trip.mounts.push(show(&e.path()));
            }
            if kind.is_dir() || mount {
                stack.push(e.path());
                continue;
            }
            // 磁碟不在的連接點：底下原有的歌還沒消失
            if kind.is_symlink() && fs::metadata(e.path()).is_err() {
                trip.miss(&e.path());
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let sheet = cue::is_cue(&name);
            if !sheet && !tags::is_audio(&name) {
                continue;
            }
            match if kind.is_symlink() { fs::metadata(e.path()) } else { e.metadata() } {
                Ok(meta) => if let Some(f) = found(&e.path(), &meta) { if sheet { cues.push(f) } else { audio.push(f) } },
                Err(_) => {
                    odd = true;
                    trip.miss(&e.path());
                }
            }
        }
        // 少了一個檔案，整軌就可能配錯，所以有 CUE 時要全部看得到才算
        let none = audio.is_empty() && cues.is_empty();
        if cut || odd && !cues.is_empty() || !none && !each(&show(&dir), audio, cues) {
            trip.miss(&dir);
            if dropped(trip) {
                return;
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Seen {
    File,
    Dir,
    Missing,
    /// 讀不到，不能下結論
    Unknown,
}

/// 用資料夾的清單確認路徑在不在。直接問檔案系統不夠：Windows 不分大小寫，只改大小寫的舊名字也會說「在」。
struct Names<'a> {
    roots: &'a [String],
    /// 根目錄在不在，一批只問一次；看完之後 `refresh` 會再確認
    top: HashMap<String, bool>,
    list: HashMap<String, Option<HashMap<String, Seen>>>,
    line: &'a Line,
}

impl Names<'_> {
    fn state(&mut self, p: &str) -> Seen {
        if self.roots.iter().any(|r| r == p) {
            let on = *self.top.entry(p.into()).or_insert_with(|| Path::new(p).is_dir());
            return if on { Seen::Dir } else { Seen::Unknown };
        }
        let path = Path::new(p);
        let (Some(up), Some(name)) = (path.parent().and_then(Path::to_str), path.file_name().and_then(|n| n.to_str())) else { return Seen::Unknown };
        match self.state(up) {
            Seen::Dir => {}
            Seen::Unknown => return Seen::Unknown,
            _ => return Seen::Missing,
        }
        let line = self.line;
        let list = self.list.entry(up.into()).or_insert_with(|| {
            let mut all = HashMap::new();
            if line.off(up) {
                return None;
            }
            for e in fs::read_dir(up).inspect_err(|_| { line.failed(up); }).ok()? {
                let e = e.ok()?;
                let kind = e.file_type().ok()?;
                let state = if kind.is_dir() || junction(&e.path(), kind) {
                    Seen::Dir
                } else if kind.is_symlink() && fs::metadata(e.path()).is_err() {
                    Seen::Unknown
                } else {
                    Seen::File
                };
                all.insert(e.file_name().to_string_lossy().into_owned(), state);
            }
            Some(all)
        });
        match list.as_ref().map(|l| l.get(name)) {
            None => Seen::Unknown,
            Some(None) => Seen::Missing,
            Some(Some(s)) => *s,
        }
    }
}

// ---------- 整軌 ----------

/// 曲號與 tag
type Songs = Vec<(i64, Value)>;

/// 把資料夾的清單換成歌：有 CUE 的整軌換成其中的每一首。結果存在 `lb_cue`，檔案沒變就不再讀：
/// 有 CUE 檔的以資料夾記一次，內嵌的以音檔記一次（不必為了它重讀同資料夾的其他檔案）。
struct Sheets {
    /// 資料夾或音檔 -> 當時的樣子
    sig: HashMap<String, String>,
    /// 有整軌的：當時的樣子 -> 資料夾或音檔。內嵌 CUE 的檔案搬家時，靠這個認出來
    at: HashMap<String, String>,
    /// 每一首的 tag
    tags: HashMap<String, String>,
    /// 以前認錯編碼的資料夾與分好的歌，用到才讀，見 `older`
    odd: Option<Vec<(String, cue::Cuts)>>,
}

fn shape(f: &Found) -> String {
    format!("2:{}:{}", f.size, (f.mtime * 1000.0).round())
}

/// 有 CUE 檔的資料夾的 `sig`，`sum` 是裡面檔案的樣子：頭尾的記號是現在的讀法。
fn sheet(sum: &str) -> String {
    format!("3{sum}.")
}

/// 以前的讀法（0.10，以及 0.8.0 以前的 `1`），編碼可能認錯，見 `resheet`。
fn former(sum: &str) -> [String; 3] {
    [format!("3{sum}"), format!("1{sum}"), format!("1{sum}.")]
}

/// 有 CUE 檔的資料夾，而且是以前讀的：是的話傳回 `sum`。`2` 開頭的是內嵌的，見 `shape`。
fn dated(sig: &str) -> Option<&str> {
    match sig.split_at_checked(1)? {
        ("1", sum) => Some(sum.trim_end_matches('.')),
        ("3", sum) => Some(sum).filter(|s| !s.ends_with('.')),
        _ => None,
    }
}

/// 這些音檔與 CUE 現在的樣子。
fn digest(audio: &[Found], cues: &[Found]) -> String {
    let mut all: Vec<Value> = audio.iter().chain(cues).map(|f| json!([base(&f.path), f.size, (f.mtime * 1000.0).round()])).collect();
    all.sort_by_key(Value::to_string);
    cue::digest(&Value::Array(all).to_string())
}

/// 資料庫裡記著整個讀不到的，見 `tags::torn`。
fn torn(db: &Connection, path: &str) -> bool {
    db.prepare_cached("SELECT tags FROM files WHERE path=? AND typeof(tags)='text'").and_then(|mut q| q.query_row([path], |r| r.get::<_, String>(0))).is_ok_and(|t| tags::torn(&load_tags(&t)))
}

/// 照資料夾裡的 CUE 分。None 表示有檔案打不開，不能下結論。
fn cut(db: &Connection, dir: &str, audio: &[Found], cues: &[Found]) -> Option<cue::Plan> {
    let names = |l: &[Found]| l.iter().map(|f| base(&f.path).to_string()).collect::<Vec<_>>();
    let of: HashMap<&str, &Found> = audio.iter().map(|f| (f.path.as_str(), f)).collect();
    let plan = cue::cuts(dir, &names(audio), &names(cues), &|p| {
        // 資料庫裡已經有、檔案也沒變的不必再讀；以前讀不到的除外
        of.get(p).and_then(|f| {
            let t: Option<String> = db.prepare_cached("SELECT tags FROM files WHERE path=? AND size=? AND abs(mtime-?)<1e-5").ok()?.query_row(params![p, f.size, f.mtime], |r| r.get(0)).ok()?;
            t.map(|t| load_tags(&t)).filter(|t| !tags::torn(t))
        }).unwrap_or_else(|| tags::read(Path::new(p)).as_object().cloned().unwrap_or_default())
    });
    audio.iter().chain(cues).all(|f| fs::File::open(&f.path).is_ok()).then_some(plan)
}

impl Sheets {
    fn new(db: &Connection) -> Result<Self> {
        let (mut sig, mut at) = (HashMap::new(), HashMap::new());
        // 資料庫可能是還原回來的，型別不對的不看
        let mut q = db.prepare("SELECT folder,sig,val='{}' FROM lb_cue WHERE typeof(folder)='text' AND typeof(sig)='text' AND typeof(val)='text'").map_err(err)?;
        let mut rows = q.query([]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let (f, s): (String, String) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
            if !r.get::<_, bool>(2).map_err(err)? {
                at.insert(s.clone(), f.clone());
            }
            sig.insert(f, s);
        }
        Ok(Self { sig, at, tags: HashMap::new(), odd: None })
    }

    /// 這個樣子之前記過的結果。兩個資料夾對調時，另一個的可能剛被蓋掉，所以取出時再核對一次。
    fn saved(&self, db: &Connection, key: &str, sig: &str) -> Result<Option<cue::Cuts>> {
        let Some(from) = (if self.sig.get(key).is_some_and(|s| s == sig) { Some(key) } else { self.at.get(sig).map(String::as_str) }) else { return Ok(None) };
        let val: Option<String> = db.query_row("SELECT val FROM lb_cue WHERE folder=? AND sig=? AND typeof(val)='text'", [from, sig], |r| r.get(0)).optional().map_err(err)?;
        Ok(val.and_then(|v| serde_json::from_str::<cue::Cuts>(&v).ok()).filter(|c| c.values().flatten().all(|x| (1..if sig.starts_with("sacd") { 256 } else { 100 }).contains(&x.0))))
    }

    fn save(&mut self, db: &Connection, key: &str, sig: String, cuts: &cue::Cuts) -> Result<()> {
        if self.sig.get(key) != Some(&sig) {
            db.execute("INSERT OR REPLACE INTO lb_cue VALUES(?,?,?)", params![key, sig, serde_json::to_string(cuts).map_err(err)?]).map_err(err)?;
            self.sig.insert(key.into(), sig);
        }
        Ok(())
    }

    fn forget(&mut self, db: &Connection, key: &str) -> Result<()> {
        self.sig.remove(key);
        db.execute("DELETE FROM lb_cue WHERE folder=?", [key]).map(drop).map_err(err)
    }

    /// 換成歌的清單，以及現在讀不出來、原有的歌要先留著的音檔。None 表示有檔案打不開，不能下結論。
    /// `had`：這個音檔原本就分成歌。
    fn expand(&mut self, db: &Connection, dir: &str, audio: Vec<Found>, cues: &[Found], had: &dyn Fn(&str) -> bool) -> Result<Option<(Vec<Found>, Vec<String>)>> {
        // SACD 自己就分好了，和 CUE 無關；混在一起會讓 CUE 配到它
        let (discs, audio): (Vec<Found>, Vec<Found>) = audio.into_iter().partition(|f| crate::sacd::is_iso(&f.path));
        let mut cuts = cue::Cuts::new();
        let mut hold = Vec::new();
        if !cues.is_empty() {
            let sum = digest(&audio, cues);
            let mut sig = sheet(&sum);
            let mut saved = self.saved(db, dir, &sig)?;
            if saved.is_none() {
                // 以前分的先照用，搬了家的歌才認得出來
                for old in former(&sum) {
                    if let Some(c) = self.saved(db, dir, &old)? {
                        (saved, sig) = (Some(c), old);
                        break;
                    }
                }
                // 以前讀不到的整軌現在讀得到了：只多分這幾個，已經分好的照舊
                if let Some(c) = &mut saved {
                    let list: Vec<&str> = audio.iter().map(|f| f.path.as_str()).filter(|p| !c.contains_key(base(p)) && torn(db, p)).collect();
                    if !list.is_empty() {
                        let Some(mut plan) = cut(db, dir, &audio, cues) else { return Ok(None) };
                        c.extend(list.into_iter().filter_map(|p| plan.cuts.remove_entry(base(p))));
                        self.sig.remove(dir);
                    }
                }
            }
            cuts = match saved {
                Some(c) => {
                    self.save(db, dir, sig, &c)?;
                    c
                }
                None => {
                    let Some(mut plan) = cut(db, dir, &audio, cues) else { return Ok(None) };
                    sig = if self.older(db, dir, &mut plan.cuts)? { format!("3{sum}") } else { sig };
                    hold = audio.iter().filter(|f| {
                        let n = base(&f.path);
                        !plan.cuts.contains_key(n) && (plan.odd || plan.bad.contains(n)) && had(&f.path)
                    }).map(|f| f.path.clone()).collect();
                    if hold.is_empty() {
                        self.save(db, dir, sig, &plan.cuts)?;
                    }
                    plan.cuts
                }
            };
        } else if self.sig.contains_key(dir) {
            self.forget(db, dir)?;
        }
        let mut out = Vec::new();
        for f in audio {
            if hold.contains(&f.path) {
                continue;
            }
            let list = match cuts.remove(base(&f.path)) {
                Some(l) => l,
                None => match self.inside(db, &f, had)? {
                    Some(l) if l.is_empty() => { out.push(f); continue }
                    Some(l) => l,
                    None => { hold.push(f.path); continue }
                },
            };
            self.split(&f, list, &mut out);
        }
        for f in discs {
            match self.disc(db, &f)? {
                None if had(&f.path) => hold.push(f.path),
                // 新的：和其他讀不到的檔案一樣，等一下再試
                None => out.push(f),
                // 播不了的照樣列出來，才看得到原因
                Some(None) => out.push(f),
                Some(Some(list)) => self.split(&f, list, &mut out),
            }
        }
        Ok(Some((out, hold)))
    }

    fn split(&mut self, f: &Found, list: Vec<(i64, Value)>, out: &mut Vec<Found>) {
        for (n, t) in list {
            let (path, t) = (cue::part(&f.path, n), dumps(&t));
            out.push(Found { path: path.clone(), mtime: f.mtime, size: cue::size(f.size, &t) });
            self.tags.insert(path, t);
        }
    }

    /// SACD 的 ISO 分成的歌；不是 SACD 的 ISO 是空的，不列出來。`Some(None)` 是播不了的 SACD，外層的 None 是現在讀不到。
    fn disc(&mut self, db: &Connection, f: &Found) -> Result<Option<Option<Songs>>> {
        let sig = format!("sacd1:{}", shape(f));
        // 只看這個檔案自己的紀錄：套裝的兩片可能一樣大、時間也一樣
        let mut cuts = if self.sig.get(&f.path) == Some(&sig) { self.saved(db, &f.path, &sig)? } else { None };
        if cuts.is_none() {
            let list = match crate::steady::quiet(|| crate::sacd::songs(Path::new(&f.path))).unwrap_or(Err(crate::sacd::Stop::Bad("SACD 的目錄壞了"))) {
                Ok(l) => Some(l),
                Err(crate::sacd::Stop::Other) => Some(Vec::new()),
                Err(crate::sacd::Stop::Bad(_)) => None,
                Err(crate::sacd::Stop::Read(_)) => return Ok(None),
            };
            cuts = Some(cue::Cuts::from([(if list.is_some() { "" } else { "bad" }.to_string(), list.unwrap_or_default())]));
        }
        let cuts = cuts.unwrap_or_default();
        self.save(db, &f.path, sig, &cuts)?;
        Ok(Some(cuts.into_iter().find(|x| x.0.is_empty()).map(|x| x.1)))
    }

    /// 以前認錯編碼的資料夾，換新版之前剛好改了檔名：曲號、起訖與聲音的規格都相同的是同一首，字先照舊才認得出來，之後由 `resheet` 換。
    /// 資料夾也搬了的，要整軌的每一首都相同；有好幾張這樣、寫的又不一樣時不猜。回傳有沒有這樣的歌。
    fn older(&mut self, db: &Connection, dir: &str, cuts: &mut cue::Cuts) -> Result<bool> {
        if self.odd.is_none() {
            let list = self.sig.iter().filter(|x| dated(x.1).is_some()).map(|(at, sig)| Ok(self.saved(db, at, sig)?.filter(cue::doubt).map(|c| (at.clone(), c))));
            self.odd = Some(list.filter_map(Result::transpose).collect::<Result<_>>()?);
        }
        let odd = self.odd.iter().flatten().flat_map(|(at, c)| c.values().map(move |l| (at == dir, l)));
        let same = |a: &(i64, Value), b: &(i64, Value)| a.0 == b.0 && ["cue", "dur", "rate", "bits"].iter().all(|k| a.1[k] == b.1[k]);
        let mut hit = false;
        for list in cuts.values_mut() {
            let mut far = odd.clone().map(|x| x.1).filter(|l| l.len() == list.len() && l.iter().zip(&*list).all(|(a, b)| same(a, b)));
            let far = far.next().filter(|l| far.all(|x| x == *l));
            for t in list {
                if let Some(was) = odd.clone().filter(|x| x.0).map(|x| x.1).chain(far).flatten().find(|x| same(x, t)) {
                    *t = was.clone();
                    hit = true;
                }
            }
        }
        Ok(hit)
    }

    /// 已經知道有內嵌 CUE 的音檔分成的歌，其他的是空的。None 表示現在讀不出來。
    fn inside(&mut self, db: &Connection, f: &Found, had: &dyn Fn(&str) -> bool) -> Result<Option<Vec<(i64, Value)>>> {
        if !cue::embeds(&f.path) || self.at.is_empty() && !self.sig.contains_key(&f.path) {
            return Ok(Some(Vec::new()));
        }
        let sig = shape(f);
        if let Some(mut c) = self.saved(db, &f.path, &sig)? {
            self.save(db, &f.path, sig, &c)?;
            return Ok(Some(c.remove("").unwrap_or_default()));
        }
        if !self.sig.contains_key(&f.path) {
            return Ok(Some(Vec::new()));
        }
        if !had(&f.path) {
            // 內容變了：先當一整首，之後由 `embedded` 重新看
            self.forget(db, &f.path)?;
            return Ok(Some(Vec::new()));
        }
        let t = tags::read(Path::new(&f.path)).as_object().cloned().unwrap_or_default();
        if t.get("ok") != Some(&json!(true)) {
            return Ok(None);
        }
        let list = cue::inside(&f.path, &t, &[]);
        self.save(db, &f.path, sig, &wrap(list.clone()))?;
        Ok(Some(list))
    }
}

fn wrap(list: Vec<(i64, Value)>) -> cue::Cuts {
    if list.is_empty() { cue::Cuts::new() } else { cue::Cuts::from([(String::new(), list)]) }
}

/// 看過的檔案，整理成和資料庫的差異。
struct Look<'a> {
    db: &'a Connection,
    sheets: Sheets,
    skip: &'a (dyn Fn(&str) -> bool + Sync),
    /// 應該在資料庫裡的
    seen: HashSet<String>,
    /// 硬碟上的
    files: HashSet<String>,
    /// 還在寫的：原有的歌先不動
    wait: HashSet<String>,
    dirs: HashSet<String>,
}

impl<'a> Look<'a> {
    fn new(db: &'a Connection, skip: &'a (dyn Fn(&str) -> bool + Sync)) -> Result<Self> {
        Ok(Self { db, sheets: Sheets::new(db)?, skip, seen: HashSet::new(), files: HashSet::new(), wait: HashSet::new(), dirs: HashSet::new() })
    }

    fn folder(&mut self, dir: &str, mut audio: Vec<Found>, cues: Vec<Found>, old: &HashMap<String, Old>, d: &mut Diff) -> bool {
        self.dirs.insert(dir.into());
        self.files.extend(audio.iter().map(|f| f.path.clone()));
        let busy: Vec<bool> = audio.iter().chain(&cues).map(|f| (self.skip)(&f.path)).collect();
        // 音檔和 CUE 還沒到齊，不能先當成一整首
        let all = busy.iter().zip(audio.iter().chain(&cues)).any(|x| *x.0 && !crate::sacd::is_iso(&x.1.path)) && (!cues.is_empty() || self.sheets.sig.contains_key(dir));
        self.wait.extend(audio.iter().zip(&busy).filter(|x| all || *x.1).map(|x| x.0.path.clone()));
        // 還在寫的 ISO 先不讀
        audio.retain(|f| !(crate::sacd::is_iso(&f.path) && self.wait.contains(&f.path)));
        let list = if all { Vec::new() } else {
            let had = |p: &str| (1..256).any(|n| old.contains_key(&cue::part(p, n)));
            match self.sheets.expand(self.db, dir, audio, &cues, &had) {
                Ok(Some((l, hold))) => { self.wait.extend(hold); l }
                Ok(None) => return false,
                Err(e) => { crate::log(&format!("讀取 CUE 失敗：{e}")); return false }
            }
        };
        for f in list {
            if !self.wait.contains(&f.path) && self.seen.insert(f.path.clone()) {
                let old = old.get(&f.path);
                d.sort(f, old);
            }
        }
        true
    }

    fn missing(&self, p: &str) -> bool {
        !self.seen.contains(p) && !self.wait.contains(cue::real(p))
    }

    /// 檔案還在、只是換一種方式列出來的，不必當成被刪去確認。
    fn finish(self, d: &mut Diff) {
        d.dropped.extend(d.gone.iter().filter(|x| self.files.contains(cue::real(&x.path))).map(|x| x.id));
        d.tags = self.sheets.tags;
    }
}

/// 沒有 CUE 檔的整軌：很長、可能內嵌 CUE、還沒看過的。回傳有整軌的音檔；看過的都記下來。
fn embedded(db: &Connection, line: &Line, o: &Options) -> Result<Vec<String>> {
    let mut sheets = Sheets::new(db)?;
    let long: Vec<String> = db.prepare("SELECT path FROM tracks WHERE dur>=600 ORDER BY id").map_err(err)?.query_map([], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let mut out = Vec::new();
    for p in long.iter().filter(|p| cue::embeds(p) && !cue::is_part(p)) {
        if sheets.sig.contains_key(p) || o.later(p) {
            continue;
        }
        o.check()?;
        if line.off(p) {
            continue;
        }
        let Some(f) = fs::metadata(p).inspect_err(|_| { line.failed(p); }).ok().and_then(|m| found(Path::new(p), &m)) else { continue };
        let Some(own) = known(db, "path=?", &[p])?.into_iter().find(|x| x.size == f.size) else { continue };
        let own = tags_of(db, own.id)?;
        let mut list = cue::inside(p, &own, &[]);
        if !list.is_empty() {
            let up = Path::new(p).parent().map(show).unwrap_or_default();
            let near = under(db, &up)?.into_iter().filter(|x| x.path != *p && !cue::is_part(&x.path) && Path::new(&x.path).parent().is_some_and(|d| show(d) == up));
            let rest = near.map(|x| Ok((x.path, tags_of(db, x.id)?))).collect::<Result<Vec<_>>>()?;
            list = cue::inside(p, &own, &rest);
        }
        // 讀的時候磁碟不見了，不能記成沒有
        if fs::File::open(p).is_err() {
            continue;
        }
        if !list.is_empty() {
            out.push(p.clone());
        }
        sheets.save(db, p, shape(&f), &wrap(list))?;
    }
    Ok(out)
}

/// 新出現的內嵌整軌分成歌。
fn unfold(db_path: &Path, cache: &Path, roots: &[String], line: &Line, o: &Options, mut sum: Summary) -> Result<Summary> {
    let list = embedded(&open(db_path)?, line, o)?;
    if !list.is_empty() {
        let more = refresh(db_path, cache, roots, &list, o)?;
        sum.total = (sum.total + more.added).saturating_sub(more.removed);
        sum.added = (sum.added + more.added).saturating_sub(more.removed);
        sum.moved += more.moved;
        sum.covers += more.covers;
        sum.held += more.held;
        sum.redone |= more.redone;
        sum.unsure.extend(more.unsure);
        sum.mounts.extend(more.mounts);
    }
    Ok(sum)
}

// ---------- 找出差異 ----------

#[derive(Clone, Debug)]
struct Old {
    id: i64,
    path: String,
    mtime: f64,
    size: i64,
}

fn known(db: &Connection, cond: &str, args: &[&str]) -> Result<Vec<Old>> {
    let mut q = db.prepare_cached(&format!("SELECT id,path,COALESCE(mtime,0),COALESCE(size,-1) FROM files WHERE {cond}")).map_err(err)?;
    let r = q.query_map(rusqlite::params_from_iter(args), |r| Ok(Old { id: r.get(0)?, path: r.get(1)?, mtime: r.get(2)?, size: r.get(3)? })).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

/// 這個路徑本身，以及底下的檔案。
fn under(db: &Connection, p: &str) -> Result<Vec<Old>> {
    let p = p.trim_end_matches(MAIN_SEPARATOR);
    // 分隔符號的下一個字元當上限，走得到路徑的索引
    let (low, high) = (format!("{p}{MAIN_SEPARATOR}"), format!("{p}{}", (MAIN_SEPARATOR as u8 + 1) as char));
    // 整軌裡的歌是「音檔|曲號」，`|` 的下一個字元是 `}`
    known(db, "path=?1 OR (path>=?2 AND path<?3) OR (path>=?1||'|' AND path<?1||'}')", &[p, &low, &high])
}

#[derive(Default)]
struct Diff {
    /// 沒有封面、附近的資料夾有變動的專輯
    bare: HashSet<i64>,
    /// 新的
    new: Vec<Found>,
    /// 路徑原本就有、內容變了
    changed: Vec<(Old, Found)>,
    gone: Vec<Old>,
    total: usize,
    trip: Trip,
    /// 這些資料夾從清單拿掉了，底下的不必確認
    dropped: Vec<i64>,
    /// 讀不到的資料夾有幾個
    lost: usize,
    /// 音樂庫原本是空的
    first: bool,
    /// 整軌裡每一首的 tag；其他的要讀檔
    tags: HashMap<String, String>,
}

impl Diff {
    fn sort(&mut self, f: Found, old: Option<&Old>) {
        match old {
            None => self.new.push(f),
            // 容許浮點誤差，Python 版掃過的檔案不必重讀
            Some(o) if o.size == f.size && (o.mtime - f.mtime).abs() < 1e-5 => {}
            Some(o) => self.changed.push((o.clone(), f)),
        }
    }
}

/// 在的、不在的，以及之後怎麼知道有沒有斷線。
fn live(roots: &[String]) -> (Vec<String>, Vec<String>, Line) {
    let (live, away): (Vec<_>, Vec<_>) = roots.iter().map(|r| normpath(r)).partition(|r| Path::new(r).is_dir());
    let line = Line::new(&live, &away);
    (live, away, line)
}

/// 掃描全部的資料夾。
pub fn scan(db_path: &Path, cache: &Path, roots: &[String], o: &Options) -> Result<Summary> {
    let mut db = open(db_path)?;
    (o.progress)("list", 0, 0);
    lib::heal(&db)?;
    let mut old: HashMap<String, Old> = known(&db, "1", &[])?.into_iter().map(|x| (x.path.clone(), x)).collect();
    let (live, away, line) = live(roots);
    let mut d = Diff { first: old.is_empty(), ..Default::default() };
    let later = |p: &str| o.later(p);
    let mut look = Look::new(&db, &later)?;
    let mut trip = Trip::default();
    for root in &live {
        o.check()?;
        walk(root, true, &mut trip, o.stop, |dir, audio, cues| look.folder(dir, audio, cues, &old, &mut d));
    }
    o.check()?;
    trip.off.iter().for_each(|b| line.cut(b));
    d.total = look.seen.len() + look.wait.len();
    // 讀不到的磁碟不算「檔案被刪」；從清單移除的資料夾才清掉
    let hidden: Vec<&String> = away.iter().chain(&trip.bad).chain(live.iter().filter(|r| line.failed(r))).collect();
    for dir in look.sheets.sig.keys().filter(|f| !look.dirs.contains(*f) && !look.files.contains(*f) && live.iter().any(|r| within(f, r)) && !hidden.iter().any(|h| within(f, h))) {
        db.execute("DELETE FROM lb_cue WHERE folder=?", [dir]).map_err(err)?;
    }
    old.retain(|p, _| look.missing(p) && !hidden.iter().any(|h| within(p, h)) && !o.later(p));
    d.dropped = old.values().filter(|x| !live.iter().any(|r| within(&x.path, r))).map(|x| x.id).collect();
    d.gone = old.into_values().collect();
    d.gone.sort_by_key(|x| x.id);
    d.lost = away.len() + trip.bad.len();
    d.trip = trip;
    look.finish(&mut d);
    let sum = apply(&mut db, cache, roots, &live, &line, d, o, true)?;
    drop(db);
    unfold(db_path, cache, roots, &line, o, sum)
}

/// 只看這些路徑：檔案、資料夾，或已經不在的。
pub fn refresh(db_path: &Path, cache: &Path, roots: &[String], paths: &[String], o: &Options) -> Result<Summary> {
    let mut db = open(db_path)?;
    let (live, _, line) = live(roots);
    let mut names = Names { roots: &live, top: HashMap::new(), list: HashMap::new(), line: &line };
    let mut paths: Vec<&String> = paths.iter().filter(|p| live.iter().any(|r| within(p, r))).collect();
    paths.sort();
    paths.dedup();
    let (mut d, mut trees): (Diff, Vec<&String>) = Default::default();
    let later = |p: &str| o.later(p);
    let mut look = Look::new(&db, &later)?;
    // 有整軌的資料夾要整個一起看：CUE 和音檔互相影響
    let mut flat: BTreeSet<String> = BTreeSet::new();
    let mut gone: BTreeMap<i64, Old> = BTreeMap::new();
    // 有圖片變動的資料夾，以及可能多了圖片的
    let (mut redo, mut near) = (HashSet::new(), HashSet::new());
    // 上層也在清單裡的，等一下會整個資料夾一起看
    let all: HashSet<&str> = paths.iter().map(|p| p.as_str()).collect();
    let alone: Vec<&String> = paths.iter().copied().filter(|p| tags::is_audio(p) && !Path::new(p).ancestors().skip(1).any(|a| a.to_str().is_some_and(|a| all.contains(a)))).collect();
    let stat = |p: &str| if line.off(p) { None } else { fs::metadata(p).inspect_err(|_| { line.failed(p); }).ok().and_then(|m| found(Path::new(p), &m)) };
    let mut met: HashMap<&str, Option<Found>> = alone.iter().map(|p| p.as_str()).zip(crate::watch::together(&alone, |p| stat(p))).collect();
    for p in paths {
        if trees.iter().any(|t| within(p, t)) {
            continue;
        }
        let state = names.state(p);
        if matches!(state, Seen::File | Seen::Missing) && (tags::is_audio(p) || cue::is_cue(p)) {
            let up = show(Path::new(p).parent().unwrap_or(Path::new("")));
            let list = names.list.get(&up).and_then(Option::as_ref);
            if list.is_some_and(|l| cue::is_cue(p) || crate::sacd::is_iso(p) || look.sheets.sig.contains_key(&up) || cue::embeds(p) && (look.sheets.sig.contains_key(p) || !look.sheets.at.is_empty()) || l.keys().any(|n| cue::is_cue(n))) {
                flat.insert(up);
                continue;
            }
        }
        match state {
            Seen::Unknown => {
                d.trip.bad.push(p.clone());
                // 最上層只有不在的時候才是這樣
                line.cut(p);
            }
            Seen::Missing => gone.extend(under(&db, p)?.into_iter().map(|x| (x.id, x))),
            Seen::File if tags::is_audio(p) => match met.remove(p.as_str()).unwrap_or_else(|| stat(p)) {
                Some(f) => if look.seen.insert(f.path.clone()) { d.sort(f, known(&db, "path=?", &[p])?.first()) },
                None => d.trip.bad.push(p.clone()),
            },
            // 圖片：這個資料夾的專輯重做封面
            Seen::File => { redo.insert(show(Path::new(p).parent().unwrap_or(Path::new("")))); }
            Seen::Dir => {
                near.insert(p.clone());
                let mut old: HashMap<String, Old> = under(&db, p)?.into_iter().map(|x| (x.path.clone(), x)).collect();
                let mut trip = Trip::default();
                walk(p, true, &mut trip, o.stop, |dir, audio, cues| look.folder(dir, audio, cues, &old, &mut d));
                old.retain(|p, _| look.missing(p) && !trip.bad.iter().any(|b| within(p, b)));
                gone.extend(old.into_values().map(|x| (x.id, x)));
                d.trip.bad.extend(trip.bad);
                d.trip.off.extend(trip.off);
                d.trip.mounts.extend(trip.mounts);
                trees.push(p);
            }
        }
    }
    for dir in flat.iter().filter(|f| !trees.iter().any(|t| within(f, t))) {
        let mut old: HashMap<String, Old> = under(&db, dir)?.into_iter().filter(|x| Path::new(&x.path).parent().is_some_and(|p| show(p) == *dir)).map(|x| (x.path.clone(), x)).collect();
        let mut trip = Trip::default();
        walk(dir, false, &mut trip, o.stop, |dir, audio, cues| look.folder(dir, audio, cues, &old, &mut d));
        old.retain(|p, _| look.missing(p) && !trip.bad.iter().any(|b| within(p, b)));
        gone.extend(old.into_values().map(|x| (x.id, x)));
        d.trip.bad.extend(trip.bad);
        d.trip.off.extend(trip.off);
    }
    o.check()?;
    // 看的途中磁碟不見了：這一批都不算數
    d.trip.off.iter().for_each(|b| line.cut(b));
    let lost: Vec<&String> = live.iter().filter(|r| line.failed(r)).collect();
    d.gone = gone.into_values().filter(|x| !lost.iter().any(|r| within(&x.path, r)) && !o.later(&x.path)).collect();
    look.finish(&mut d);
    near.extend(redo.iter().cloned());
    if !near.is_empty() {
        d.bare = bare(&db, Some(&near)).map_err(err)?;
    }
    for dir in redo {
        db.execute("UPDATE albums SET cover_sig=NULL WHERE n>0 AND folder IN (?,?)", [&dir, &show(Path::new(&dir).parent().unwrap_or(Path::new("")))]).map_err(err)?;
    }
    let sum = apply(&mut db, cache, roots, &live, &line, d, o, false)?;
    drop(db);
    if sum.changed() { unfold(db_path, cache, roots, &line, o, sum) } else { Ok(sum) }
}

/// 監看漏掉通知時，找出和資料庫不同的路徑。只列資料夾，不開檔案。
pub fn differs(db_path: &Path, root: &str, stop: &AtomicBool) -> Result<Vec<String>> {
    compare(db_path, root, stop).map(|x| x.0)
}

/// 同 `differs`，另外回傳看不清楚、要晚點再看的。
pub(crate) fn compare(db_path: &Path, root: &str, stop: &AtomicBool) -> Result<(Vec<String>, Vec<String>)> {
    let db = open(db_path)?;
    let mut old: HashMap<String, Old> = under(&db, root)?.into_iter().map(|x| (x.path.clone(), x)).collect();
    let (mut trip, mut d) = (Trip::default(), Diff::default());
    let mut look = Look::new(&db, &|_| false)?;
    walk(root, true, &mut trip, stop, |dir, audio, cues| look.folder(dir, audio, cues, &old, &mut d));
    if stop.load(Ordering::Relaxed) || !Path::new(root).is_dir() {
        return Ok(Default::default());
    }
    old.retain(|p, _| look.missing(p) && !trip.bad.iter().any(|b| within(p, b)));
    let all = d.new.into_iter().chain(d.changed.into_iter().map(|x| x.1)).map(|f| f.path).chain(old.into_keys());
    Ok((all.map(|p| cue::real(&p).to_string()).collect::<BTreeSet<_>>().into_iter().collect(), trip.bad))
}

// ---------- 認出移動的檔案 ----------

/// 舊的檔案現在在哪裡。`tags` 是有重讀時的新內容。
struct Move {
    old: Old,
    to: Found,
    tags: Option<String>,
}

/// 從檔名看不出來的部分：同一個檔案改了名字，這些也不會變。
fn body(t: &Map<String, Value>) -> String {
    let mut t = t.clone();
    // 沒有 tag 時，這三項來自檔名
    for k in ["title", "track", "disc"] {
        t.remove(k);
    }
    dumps(&Value::Object(t))
}

/// 存著的內容該不該用現在的方法再讀一次：0.7 以前讀不到文字的，以及 0.8.0 以前像是認錯編碼的、只讀到一部分的。
fn doubts(path: &str, t: &Map<String, Value>) -> [bool; 3] {
    [tags::bare(t), tags::misread(path, t), tags::partial(path, t)]
}

/// 換一種方法再讀一次的檔案：路徑、哪一種方法。有很多檔案大小相同時，同一個不必一直打開。
type Again = HashMap<(String, Option<bool>), Map<String, Value>>;

/// 檔案沒有變、只是讀的方法改過的，`old` 與 `new` 看起來會不一樣；這時照以前與現在的方法各讀一次，才認得出是同一個。
/// 看旁邊的歌才認出編碼的（見 `beside`）反過來：單獨讀又是亂碼。
fn before(old: &Map<String, Value>, new: &Map<String, Value>, path: &str, again: &mut Again) -> Option<Map<String, Value>> {
    let own = body(old);
    if own == body(new) || cue::is_part(path) {
        return None;
    }
    // 那時候讀得到的幾欄現在都一樣，就是同一個；多的是長度
    if tags::torn(old) {
        return Some(old.iter().filter(|(k, v)| matches!(k.as_str(), "ok" | "err") || new.get(*k) == Some(v)).map(|(k, v)| (k.clone(), v.clone())).collect());
    }
    for bare in [Some(tags::bare(old)), None] {
        let read = || bare.map_or_else(|| tags::read(Path::new(path)), |b| tags::plain(Path::new(path), b));
        let t = again.entry((path.into(), bare)).or_insert_with(|| read().as_object().cloned().unwrap_or_default());
        if body(t) == own {
            return Some(t.clone());
        }
    }
    let was = || dumps(&Value::Object(old.clone()));
    let t = tags::hinted(path, new, |s| was().contains(&json!(s).to_string()))?;
    Some(t.as_object().cloned().unwrap_or_default())
}

/// `from` 是原本的路徑。
fn alike(from: &str, old: &Map<String, Value>, new: &Map<String, Value>, path: &str) -> bool {
    let (was, read) = (body(old), if body(old) == body(new) { None } else { before(old, new, path, &mut Again::new()) });
    let t = read.as_ref().unwrap_or(new);
    was == body(t) && (tags::torn(old) || !another(from, old, path, t))
}

/// 其他的都相同，歌名與曲號卻都不同，而且歌名不是檔名來的：是大小剛好一樣的另一首（固定位元率的常有）。
fn another(from: &str, old: &Map<String, Value>, path: &str, new: &Map<String, Value>) -> bool {
    let named = |p: &str, t: &Map<String, Value>| t.get("title").and_then(Value::as_str).is_some_and(|t| Path::new(cue::real(p)).file_stem().is_some_and(|s| s.to_string_lossy().trim_end().ends_with(t)));
    old.get("title") != new.get("title") && (number(old).is_none() || number(old) != number(new)) && !tags::bare(old) && !(named(from, old) && named(path, new))
}

fn base(p: &str) -> &str {
    p.rsplit(MAIN_SEPARATOR).next().unwrap_or(p)
}

/// 路徑結尾有幾段相同。
fn tail(a: &str, b: &str) -> usize {
    a.rsplit(MAIN_SEPARATOR).zip(b.rsplit(MAIN_SEPARATOR)).take_while(|(x, y)| x == y).count()
}

/// 分數最高的一個；有兩個一樣高就不選。
fn best<T>(list: impl Iterator<Item = (usize, T)>) -> Option<T> {
    let mut top: Option<(usize, Option<T>)> = None;
    for (n, x) in list {
        match &mut top {
            Some((m, _)) if n < *m => {}
            Some((m, t)) if n == *m => *t = None,
            _ => top = Some((n, Some(x))),
        }
    }
    top?.1
}

fn tags_of(db: &Connection, id: i64) -> Result<Map<String, Value>> {
    let t: Option<Option<String>> = db.prepare_cached("SELECT tags FROM files WHERE id=?").map_err(err)?.query_row([id], |r| r.get(0)).optional().map_err(err)?;
    Ok(load_tags(&t.flatten().unwrap_or_default()))
}

/// 大小、時間都相同的：檔名也相同就直接算同一個檔案，否則讀 tag 確認。
/// 檔名互換或整批重新編號時，新舊路徑會重疊，所以內容變了的檔案也一起看。
fn moves(db: &Connection, d: &mut Diff, o: &Options) -> Result<Vec<Move>> {
    if d.gone.is_empty() && (d.changed.is_empty() || d.new.is_empty() && d.changed.len() < 2) || d.new.is_empty() && d.changed.is_empty() {
        return Ok(Vec::new());
    }
    let olds: Vec<&Old> = d.gone.iter().chain(d.changed.iter().map(|x| &x.0)).collect();
    let news: Vec<&Found> = d.new.iter().chain(d.changed.iter().map(|x| &x.1)).collect();
    let (mut by_size, mut rival): (HashMap<i64, Vec<usize>>, HashMap<i64, Vec<usize>>) = Default::default();
    olds.iter().enumerate().for_each(|(i, x)| by_size.entry(x.size).or_default().push(i));
    news.iter().enumerate().for_each(|(i, x)| rival.entry(x.size).or_default().push(i));
    let near = |o: &Old, n: &Found| (o.mtime - n.mtime).abs() < NEAR && o.path != n.path;
    // 兩邊都各自認為對方是最像的一個才算
    let mut pairs: Vec<(usize, usize, Option<String>)> = Vec::new();
    let mut unsure: Vec<(usize, usize)> = Vec::new();
    for (i, n) in news.iter().enumerate() {
        let Some(list) = by_size.get(&n.size) else { continue };
        let list: Vec<usize> = list.iter().copied().filter(|o| near(olds[*o], n)).collect();
        let Some(o) = best(list.iter().map(|o| (tail(&olds[*o].path, &n.path), *o))) else { continue };
        let back = best(rival[&n.size].iter().copied().filter(|x| near(olds[o], news[*x])).map(|x| (tail(&olds[o].path, &news[x].path), x)));
        if back != Some(i) {
            continue;
        }
        if base(&olds[o].path) == base(&n.path) {
            pairs.push((o, i, None));
            continue;
        }
        unsure.push((o, i));
    }
    // 每首新的只會在這裡出現一次；整批改檔名時有幾千首要讀
    let read = |x: &(usize, usize)| d.tags.get(&news[x.1].path).map_or_else(|| tags::read(Path::new(&news[x.1].path)), |t| Value::Object(load_tags(t)));
    ordered(&unsure, o.threads(), o.stop, read, |k, t| {
        let (o, i) = unsure[k];
        let old = tags_of(db, olds[o].id)?;
        let now = t.as_object().cloned().unwrap_or_default();
        if alike(&olds[o].path, &old, &now, &news[i].path) {
            // 認錯編碼的先照舊，之後由 `reread` 換，歌詞與專輯的資料才跟得上；看旁邊的歌才認出來的也照舊
            pairs.push((o, i, (body(&old) == body(&now) || tags::bare(&old)).then(|| dumps(&t))));
        }
        Ok(())
    })?;
    let mut out: Vec<Move> = pairs.into_iter().map(|(o, i, tags)| Move { old: olds[o].clone(), to: news[i].clone(), tags }).collect();
    let (from, to): (HashSet<i64>, HashSet<&str>) = (out.iter().map(|m| m.old.id).collect(), out.iter().map(|m| m.to.path.as_str()).collect());
    d.gone.retain(|x| !from.contains(&x.id));
    d.new.retain(|x| !to.contains(x.path.as_str()));
    // 位置被搬進來的歌占走、自己又沒有搬走的：是不見了，紀錄不能算到搬進來的那首
    let over: Vec<Old> = d.changed.iter().filter(|(o, _)| !from.contains(&o.id) && to.contains(o.path.as_str())).map(|x| x.0.clone()).collect();
    // 搬走之後，原本的路徑又放了別的檔案：那是新的
    let (moved, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut d.changed).into_iter().partition(|(o, _)| from.contains(&o.id));
    d.changed = stay.into_iter().filter(|(_, f)| !to.contains(f.path.as_str())).collect();
    d.new.extend(moved.into_iter().map(|x| x.1).filter(|f| !to.contains(f.path.as_str())));
    out.extend(evict(d, over));
    Ok(out)
}

/// 同一個資料夾裡互換了檔名、又都改了標籤的（`Track 01` 和 `Track 02` 對調）：路徑都還在，只看路徑的話紀錄會跟著檔名走。
///
/// 每一首現在的長度（到 0.01 秒）、規格與大小都剛好是另一首原本的、和自己原本的不同，而且彼此剛好湊成一圈才算；
/// 一樣長的有兩首、大小差不多分不出來的、內容可疑的都不猜，照舊當成同一個檔案改了標籤。
fn swapped(db: &Connection, d: &mut Diff, o: &Options) -> Result<Vec<Move>> {
    let mut at: HashMap<&str, Vec<usize>> = HashMap::new();
    d.changed.iter().enumerate().filter(|(_, x)| !cue::is_part(&x.1.path)).for_each(|(i, x)| at.entry(dir(&x.1.path)).or_default().push(i));
    // 只改標籤的，大小和原本差不多：不必先讀
    let near = |a: usize, b: usize| (d.changed[a].1.size - d.changed[b].0.size).abs() <= PAD;
    let some: Vec<usize> = at.values().filter(|l| l.len() > 1 && l.len() <= 1000).flat_map(|l| l.iter().copied().filter(|i| !near(*i, *i) && l.iter().any(|j| near(*i, *j)))).collect();
    if some.len() < 2 {
        return Ok(Vec::new());
    }
    let sound = |path: &str, t: &Map<String, Value>| Trace::new(path, 0, t).map(|x| x.sound);
    // 現在的標籤與聲音、原本的聲音
    let mut now: HashMap<usize, (String, String)> = HashMap::new();
    ordered(&some, o.threads(), o.stop, |i| tags::read(Path::new(&d.changed[*i].1.path)), |k, t| {
        let path = &d.changed[some[k]].1.path;
        let m = load_tags(&dumps(&t));
        if let Some(s) = sound(path, &m).filter(|_| !tags::unreadable(&t) && !doubts(path, &m).contains(&true)) {
            now.insert(some[k], (dumps(&t), s));
        }
        Ok(())
    })?;
    let mut was: HashMap<usize, String> = HashMap::new();
    for i in at.values().filter(|l| l.iter().any(|i| now.contains_key(i))).flatten() {
        if let Some(s) = sound(&d.changed[*i].0.path, &tags_of(db, d.changed[*i].0.id)?) {
            was.insert(*i, s);
        }
    }
    let mut from: HashMap<usize, usize> = HashMap::new();
    for l in at.values() {
        for i in l {
            let Some((_, s)) = now.get(i) else { continue };
            let same: Vec<usize> = l.iter().copied().filter(|j| was.get(j) == Some(s)).collect();
            // 現在一樣長的也只能有一首
            if let [j] = same[..] {
                if j != *i && near(*i, j) && l.iter().filter(|x| now.get(x).is_some_and(|n| n.1 == *s)).count() == 1 {
                    from.insert(*i, j);
                }
            }
        }
    }
    // 湊不成一圈的拿掉，直到不再變少
    loop {
        let (n, to): (usize, HashSet<usize>) = (from.len(), from.values().copied().collect());
        let has: HashSet<usize> = from.keys().copied().collect();
        from.retain(|i, j| to.contains(i) && has.contains(j));
        if from.len() == n {
            break;
        }
    }
    // 讀過的留著，等一下不必再讀一次
    let mut out: Vec<Move> = Vec::new();
    for (i, (t, _)) in now {
        let f = d.changed[i].1.clone();
        match from.get(&i) {
            Some(j) => out.push(Move { old: d.changed[*j].0.clone(), to: f, tags: Some(t) }),
            None => drop(d.tags.insert(f.path, t)),
        }
    }
    let gone: HashSet<i64> = out.iter().map(|m| m.old.id).collect();
    d.changed.retain(|x| !gone.contains(&x.0.id));
    Ok(out)
}

/// 讓出位置，當成不見了。
fn evict(d: &mut Diff, list: Vec<Old>) -> Vec<Move> {
    let mark = stamp();
    list.into_iter().map(|old| {
        let path = format!("{mark}{}", old.path);
        d.gone.push(Old { path: path.clone(), ..old.clone() });
        Move { to: Found { path, mtime: old.mtime, size: old.size }, old, tags: None }
    }).collect()
}

/// 內容變了的檔案，其實是以前不見的那一首回來，占了別首的位置。
fn returned(db: &Connection, d: &mut Diff) -> Result<Vec<Move>> {
    let mut hit = HashSet::new();
    for (o, f) in &d.changed {
        let was: Vec<(String, String)> = db.prepare_cached("SELECT path,COALESCE(tags,'') FROM lb_gone WHERE size=? AND ABS(mtime-?)<? AND path<>?").map_err(err)?
            .query_map(params![f.size, f.mtime, NEAR, f.path], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
        if !was.is_empty() {
            let now = tags::read(Path::new(&f.path)).as_object().cloned().unwrap_or_default();
            if was.iter().any(|(p, t)| alike(p, &load_tags(t), &now, &f.path)) {
                hit.insert(o.id);
            }
        }
    }
    let (back, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut d.changed).into_iter().partition(|x| hit.contains(&x.0.id));
    d.changed = stay;
    let (olds, news): (Vec<_>, Vec<_>) = back.into_iter().unzip();
    d.new.extend(news);
    Ok(evict(d, olds))
}

/// 位置被別首歌占走的檔案，紀錄先放在這個開頭的路徑底下；真正的路徑不會這樣開頭。檔案再出現時照樣接得回來。
const PARKED: char = '\u{2}';

fn stamp() -> String {
    format!("{PARKED}{}{}", (lib::now() * 1000.0) as i64, std::path::MAIN_SEPARATOR)
}

/// 有「路徑」欄的表都跟著改，不必知道是哪個功能的：最愛、播放紀錄、播放清單……
/// `join` 是兩份一樣的檔案合成一份；否則目的地原本的紀錄屬於以前在那裡的另一首歌，移開放著。
fn follow(db: &Connection, list: &[(String, String)], join: bool) -> rusqlite::Result<()> {
    if list.is_empty() {
        return Ok(());
    }
    db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS i_move(old TEXT PRIMARY KEY, new TEXT, aside INT) WITHOUT ROWID; DELETE FROM i_move;")?;
    {
        let mut q = db.prepare_cached("INSERT OR REPLACE INTO i_move VALUES(?,?,0)")?;
        for (old, new) in list {
            q.execute([old, new])?;
        }
    }
    if join {
        // 清單裡兩份都有的，改成記留下的那一份
        let both: Vec<(i64, i64)> = db.prepare("SELECT a.id,b.id FROM i_move m JOIN main.pl_song a ON a.path=m.old JOIN main.pl_song b ON b.path=m.new")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        for (id, to) in both {
            crate::playlist::join(db, id, to).map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
        }
        // 兩份都說過多播或少播的，照後說的
        db.execute("DELETE FROM main.taste WHERE path IN (SELECT m.old FROM i_move m JOIN main.taste a ON a.path=m.old JOIN main.taste b ON b.path=m.new WHERE a.at<b.at)", [])?;
    } else {
        // 原本在那裡的就是同一個檔案時（改名又改回來），紀錄接著用
        db.execute("INSERT INTO i_move SELECT DISTINCT new,new,0 FROM i_move JOIN files f ON f.path=new JOIN lb_gone g ON g.path=new
            WHERE g.size=f.size AND ABS(g.mtime-f.mtime)<? AND new NOT IN (SELECT old FROM i_move)", [NEAR])?;
        db.execute("DELETE FROM lb_gone WHERE path IN (SELECT old FROM i_move WHERE old=new)", [])?;
        db.execute("INSERT INTO i_move SELECT DISTINCT new,?||new,1 FROM i_move WHERE new NOT IN (SELECT old FROM i_move)", [stamp()])?;
    }
    let mut tables: Vec<(String, &str, &str)> = db.prepare("SELECT m.name FROM main.sqlite_master m WHERE m.type='table' AND m.name NOT IN ('files','tracks','lb_gone') AND m.name NOT LIKE 'bk\\_%' ESCAPE '\\'
        AND EXISTS(SELECT 1 FROM pragma_table_info(m.name) c WHERE c.name='path')")?.query_map([], |r| Ok((r.get(0)?, "path", "1")))?.collect::<rusqlite::Result<_>>()?;
    // 復原紀錄要不要跟著，看更正會不會搬，所以在它前面
    tables.push(("lb_undo".into(), "key", "kind='track'"));
    tables.push(("lb_edit".into(), "key", "kind='track'"));
    for (t, col, cond) in tables {
        let t = t.replace('"', "\"\"");
        let all = cond;
        let cond = match t.as_str() {
            "pl_song" => format!("{cond} AND path NOT IN (SELECT old FROM i_move WHERE new=old OR new>=char(2) AND new<char(3))"),
            // 還原備份之後，手機的代號已經指著新的位置，不是別首歌的
            "ph_key" => format!("{cond} AND path NOT IN (SELECT old FROM i_move WHERE aside AND old NOT IN (SELECT path FROM lb_gone))"),
            // 留下的那份自己更正過，就照它的
            "lb_edit" | "lb_undo" if join => format!("{cond} AND NOT EXISTS(SELECT 1 FROM i_move m JOIN main.lb_edit e ON e.kind='track' AND e.key=m.new WHERE m.old={t}.key)"),
            _ => cond.to_string(),
        };
        // 分兩步：兩個檔案互換名字時，不會在中途撞在一起。
        // 播放清單的歌被別首占走位置時只是沒有檔案，不能整筆換掉，不然清單裡就少一首
        let room = if t == "pl_song" && !join { "UPDATE main.pl_song SET path=NULL,lost=COALESCE(lost,at) WHERE path IN (SELECT new FROM i_move);" } else { "" };
        db.execute_batch(&format!("UPDATE OR REPLACE main.\"{t}\" SET {col}=char(1)||(SELECT new FROM i_move WHERE old=\"{t}\".{col}) WHERE {cond} AND {col} IN (SELECT old FROM i_move); {room}
            UPDATE OR REPLACE main.\"{t}\" SET {col}=substr({col},2) WHERE {all} AND {col}>=char(1) AND {col}<char(2);"))?;
    }
    db.execute("UPDATE OR REPLACE lb_gone SET path=(SELECT new FROM i_move WHERE old=lb_gone.path) WHERE path IN (SELECT old FROM i_move WHERE aside)", []).map(drop)
}

fn carry(db: &Connection, list: &[Move]) -> rusqlite::Result<()> {
    for m in list {
        db.prepare_cached("UPDATE files SET path=char(1)||?,mtime=?,size=?,tags=COALESCE(?,tags) WHERE id=?")?.execute(params![m.to.path, m.to.mtime, m.to.size, m.tags, m.old.id])?;
    }
    db.execute("UPDATE files SET path=substr(path,2) WHERE path>=char(1) AND path<char(2)", [])?;
    // 其餘的 tag 可能還要讀很久；這段時間播放、按最愛都要用新的路徑
    for m in list {
        db.prepare_cached("UPDATE tracks SET path=? WHERE id=?")?.execute(params![m.to.path, m.old.id])?;
    }
    follow(db, &list.iter().map(|m| (m.old.path.clone(), m.to.path.clone())).collect::<Vec<_>>(), false)
}

/// 同一首歌的線索，由強到弱：大小與內容都相同；內容與檔名相同（改過 tag）；曲名、演出者、專輯與長度相同（換了音質或格式）。
fn traces(path: &str, size: i64, t: &Map<String, Value>) -> [Option<String>; 3] {
    let dur = t.get("dur").and_then(Value::as_f64).unwrap_or(0.0);
    let get = |k: &str| t.get(k).filter(|v| v.as_str().is_none_or(|s| !s.is_empty())).cloned();
    // 有版權鎖、要密碼的放不出來，但長度與歌名是真的；看不懂聲音的沒有長度
    let good = dur > 0.0;
    let song = (|| Some(json!([get("title")?, get("artist")?, get("album")?, (dur * 5.0).round()]).to_string()))();
    [good.then(|| format!("{size}|{}", body(t))),
     good.then(|| json!([base(path), dur, get("rate"), get("bits")]).to_string()),
     song.filter(|_| good)]
}

struct Fresh {
    id: i64,
    file: Found,
    tags: String,
}

/// 讀過 tag 之後再認一次。`gone` 裡認出來的會拿掉。
fn recognise(fresh: &mut Vec<Fresh>, gone: &mut Vec<(Old, Map<String, Value>)>, levels: std::ops::Range<usize>) -> Vec<(Old, Fresh)> {
    let mut out = Vec::new();
    for level in levels {
        if fresh.is_empty() || gone.is_empty() {
            break;
        }
        let mut at: HashMap<String, (Vec<usize>, Vec<usize>)> = HashMap::new();
        for (i, (o, t)) in gone.iter().enumerate() {
            if let Some(k) = traces(&o.path, o.size, t)[level].take() {
                at.entry(k).or_default().1.push(i);
            }
        }
        // 大小與其他標籤都相同，歌名卻不同、曲號也對不上的是另一首（固定位元率的常常一樣大）。沒讀到標籤的沒有歌名可以比
        let name = |t: &Map<String, Value>| (level == 0 && !tags::bare(t)).then(|| (t.get("title").cloned(), number(t)));
        let named: Vec<_> = gone.iter().map(|x| name(&x.1)).collect();
        let mut called = vec![None; fresh.len()];
        // 讀的方法改過的：大小相同時，用以前的讀法再比一次
        let mut same: HashMap<i64, Vec<&Map<String, Value>>> = HashMap::new();
        gone.iter().filter(|_| level == 0).for_each(|g| same.entry(g.0.size).or_default().push(&g.1));
        let mut again = Again::new();
        for (i, x) in fresh.iter_mut().enumerate() {
            let t = load_tags(&x.tags);
            let key = |t: &Map<String, Value>| traces(&x.file.path, x.file.size, t)[level].take().filter(|k| at.contains_key(k));
            let k = key(&t).or_else(|| same.get(&x.file.size)?.iter().find_map(|old| {
                let was = before(old, &t, &x.file.path, &mut again)?;
                if !tags::bare(old) && was.get("title") != old.get("title") && (number(old).is_none() || number(&was) != number(old)) {
                    return None;
                }
                let k = key(&was)?;
                // 字照舊，該換的由 `reread` 換，用名稱當鍵的資料才跟得上。沒讀到文字的，歌名來自檔名，用新的
                if !tags::bare(old) {
                    x.tags = dumps(&Value::Object((*old).clone()));
                }
                Some(k)
            }));
            if let Some(k) = k {
                called[i] = name(&load_tags(&x.tags));
                at.entry(k).or_default().0.push(i);
            }
        }
        let fits = |n: usize, o: usize| match (&called[n], &named[o]) {
            (Some(a), Some(b)) => a.0 == b.0 || a.1.is_some() && a.1 == b.1,
            _ => true,
        };
        let mut pairs = Vec::new();
        for (news, olds) in at.into_values() {
            for n in &news {
                let score = |a: usize, b: usize| tail(&fresh[a].file.path, &gone[b].0.path);
                let Some(o) = best(olds.iter().filter(|o| fits(*n, **o)).map(|o| (score(*n, *o), *o))) else { continue };
                if best(news.iter().filter(|n| fits(**n, o)).map(|n| (score(*n, o), *n))) == Some(*n) {
                    pairs.push((*n, o));
                }
            }
        }
        out.extend(split(fresh, gone, pairs));
    }
    out
}

/// 把認出來的（`fresh` 的第幾個、`gone` 的第幾個）拿出來。
fn split(fresh: &mut Vec<Fresh>, gone: &mut Vec<(Old, Map<String, Value>)>, mut pairs: Vec<(usize, usize)>) -> Vec<(Old, Fresh)> {
    let (a, b): (HashSet<usize>, HashSet<usize>) = pairs.iter().copied().unzip();
    let mut new: HashMap<usize, Fresh> = HashMap::new();
    *fresh = std::mem::take(fresh).into_iter().enumerate().filter_map(|(i, x)| if a.contains(&i) { new.insert(i, x); None } else { Some(x) }).collect();
    let mut old: HashMap<usize, Old> = HashMap::new();
    *gone = std::mem::take(gone).into_iter().enumerate().filter_map(|(i, x)| if b.contains(&i) { old.insert(i, x.0); None } else { Some(x) }).collect();
    pairs.sort();
    pairs.into_iter().filter_map(|(n, o)| Some((old.remove(&o)?, new.remove(&n)?))).collect()
}

/// 片號與曲號；沒有曲號是 None。沒寫片號的當成第一片。
fn number(t: &Map<String, Value>) -> Option<(i64, i64)> {
    let n = |k: &str| t.get(k).and_then(Value::as_i64).filter(|n| *n > 0);
    Some((n("disc").unwrap_or(1), n("track")?))
}

/// 改標籤最多讓檔案大小差這麼多；換了封面的會超過，那時要整張一起看。
const PAD: i64 = 128 << 10;

/// 一首歌裡，改了標籤與檔名之後還看得出來的。
struct Trace { dir: String, sound: String, title: String, who: String, album: String, no: Option<(i64, i64)>, size: Option<i64>, backs: Vec<String>, marks: Vec<String>, told: String }

impl Trace {
    fn new(path: &str, size: i64, t: &Map<String, Value>) -> Option<Self> {
        // 歌名裡這些字不一樣的，是同一首的另一個版本：伴奏、別種語言、各角色唱的，常常和本曲一樣長
        static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^a-z])(inst(?:rumental)?|off|vocal|vocalless|vo|less|karaoke|remix|mix|live|ver|version|edit|size|short|full|long|acoustic|piano|orchestra|demo|cover|english|japanese|chinese|korean|solo|duet)(?:[^a-z]|$)|(カラオケ|インスト|オフボーカル|伴奏|伴唱|純音|纯音|ミックス|ライブ|バージョン|サイズ|カバー|ソロ|日本語|英語|中文|中国語|国語|國語|粤語|粵語)").expect("內建的規則"));
        let dur = t.get("dur").and_then(Value::as_f64).filter(|d| *d > 0.0 && t.get("ok") == Some(&json!(true)))?;
        let text = |k: &str| t.get(k).filter(|v| !v.is_null()).map(|v| norm(&v.as_str().map_or_else(|| dumps(v), str::to_string))).unwrap_or_default();
        let title = text("title");
        let told: String = t.get("title").and_then(Value::as_str).unwrap_or_default().nfkc().collect::<String>().to_lowercase();
        let mut marks: Vec<String> = MARK.captures_iter(&told).filter_map(|c| Some(c.get(1).or(c.get(2))?.as_str().into())).collect();
        marks.sort();
        static BACK: LazyLock<Regex> = LazyLock::new(|| Regex::new("^(?:inst.*|vo.*|off|less|karaoke|カラオケ|インスト|オフボーカル|伴[奏唱]|純音|纯音)$").expect("內建的規則"));
        let (backs, marks) = marks.into_iter().partition(|m| BACK.is_match(m));
        Some(Self { dir: dir(path).into(), sound: json!([tags::ext(cue::real(path)), dur, t.get("rate"), t.get("bits")]).to_string(), who: text("artist"), album: text("album"), no: number(t),
                    size: (!cue::is_part(path)).then_some(size), title, backs, marks, told })
    }

    /// 可能是同一首：聲音的規格與長度（到 0.01 秒）已經相同，歌名或曲號也要相同一個。數字越大越像。
    fn like(&self, o: &Self) -> usize {
        let (title, no) = (self.title == o.title, self.no.is_some() && self.no == o.no);
        // 同一張的同一個曲號，是替歌名補上「(Album Ver.)」；補的是「伴奏」的還是要當成另一首
        let there = no && self.dir == o.dir && !self.album.is_empty() && self.album == o.album;
        if title || self.backs == o.backs && (there || self.marks == o.marks) { 2 * usize::from(title) + usize::from(no) } else { 0 }
    }

    fn size_near(&self, o: &Self) -> bool {
        self.size.zip(o.size).is_some_and(|(a, b)| (a - b).abs() <= PAD)
    }

    /// 只看這一首就夠確定：大小差不多，而且歌名看得出是同一個、演出者或專輯也有一個沒改；或是還在原本的資料夾，演出者、專輯與曲號都沒改。
    /// 歌名與專輯都改了的不算：同一個人的 TV size 常常一樣長、都是第一首。
    fn sure(&self, o: &Self) -> bool {
        let same = |a: &str, b: &str| !a.is_empty() && a == b;
        // 一樣，或只是後面多了附註：「夢」「夢 -本編-」
        let noted = |a: &str, b: &str| !a.is_empty() && b.strip_prefix(a).is_some_and(|r| !r.starts_with(char::is_alphanumeric));
        let near = same(&self.title, &o.title) || noted(&self.told, &o.told) || noted(&o.told, &self.told);
        let (album, who) = (same(&self.album, &o.album), same(&self.who, &o.who));
        self.size_near(o) && (near && (album || who) || self.dir == o.dir && album && who && self.no.is_some() && self.no == o.no)
    }
}

/// 同一次掃描裡「改了標籤、又改了檔名」的：上面的線索全部對不上，只剩聲音的長度與規格。一首一首比不夠可靠，
/// 所以看是不是只有一個可能，再加上別的證據（`Trace::sure`），或同一個資料夾有三首以上、長度各不相同的都對得上。
/// `known` 是上面已經認出來的，也算同一張的證據；`moved` 是沒改內容、只搬了位置的（編號）。
fn retagged(db: &Connection, fresh: &mut Vec<Fresh>, gone: &mut Vec<(Old, Map<String, Value>)>, known: &[(Old, Fresh)], moved: &[i64]) -> Result<Vec<(Old, Fresh)>> {
    if fresh.is_empty() || gone.is_empty() {
        return Ok(Vec::new());
    }
    let olds: Vec<Option<Trace>> = gone.iter().map(|(o, t)| Trace::new(&o.path, o.size, t)).collect();
    let news: Vec<Option<Trace>> = fresh.iter().map(|x| Trace::new(&x.file.path, x.file.size, &load_tags(&x.tags))).collect();
    let mut by: HashMap<&str, (Vec<usize>, Vec<usize>)> = HashMap::new();
    olds.iter().enumerate().for_each(|(i, x)| if let Some(x) = x { by.entry(&x.sound).or_default().1.push(i) });
    news.iter().enumerate().for_each(|(i, x)| if let Some(e) = x.as_ref().and_then(|x| by.get_mut(x.sound.as_str())) { e.0.push(i) });
    let (from, to) = (|i: usize| olds[i].as_ref().expect("有長度的"), |i: usize| news[i].as_ref().expect("有長度的"));
    // 每一對資料夾裡互相最像的
    let mut pairs: BTreeMap<(&str, &str), Vec<(usize, usize)>> = BTreeMap::new();
    for (n, o) in by.values().filter(|x| x.0.len() * x.1.len() <= 1 << 20) {
        // 每一對資料夾裡，每一首（新的、舊的分開）最像的是誰；一樣像的不算
        type Top = HashMap<usize, (usize, Option<usize>)>;
        let mut near: HashMap<(&str, &str), [Top; 2]> = HashMap::new();
        for (n, o) in n.iter().flat_map(|n| o.iter().map(move |o| (*n, *o))) {
            let score = from(o).like(to(n));
            if score > 0 {
                let tops = near.entry((&from(o).dir, &to(n).dir)).or_default();
                for (top, me, it) in [(0, n, o), (1, o, n)] {
                    let e = tops[top].entry(me).or_insert((score, Some(it)));
                    match score.cmp(&e.0) {
                        std::cmp::Ordering::Greater => *e = (score, Some(it)),
                        std::cmp::Ordering::Equal if e.1 != Some(it) => e.1 = None,
                        _ => {}
                    }
                }
            }
        }
        for (dirs, [a, b]) in near {
            pairs.entry(dirs).or_default().extend(a.iter().filter_map(|(n, x)| Some((*n, x.1?))).filter(|(n, o)| b.get(o).is_some_and(|x| x.1 == Some(*n))));
        }
    }
    let count = |l: &[Option<Trace>]| l.iter().flatten().fold(HashMap::new(), |mut m: HashMap<String, usize>, x| { *m.entry(x.dir.clone()).or_default() += 1; m });
    let (left, came) = (count(&olds), count(&news));
    let mut hit: Vec<(bool, usize, usize)> = Vec::new();
    let ids: HashSet<i64> = fresh.iter().chain(known.iter().map(|x| &x.1)).map(|x| x.id).chain(moved.iter().copied()).collect();
    let mut along: HashMap<(&str, &str), Vec<String>> = HashMap::new();
    for (o, x) in known {
        if let Some(t) = Trace::new(&x.file.path, x.file.size, &load_tags(&x.tags)) {
            along.entry((dir(&o.path), dir(&x.file.path))).or_default().push(t.sound);
        }
    }
    for ((a, z), list) in &pairs {
        // 搬進本來就有歌的資料夾，分不出是併進那張專輯還是另外買的
        if a != z && under(db, z)?.iter().any(|x| dir(&x.path) == *z && !ids.contains(&x.id)) {
            continue;
        }
        let same = along.get(&(*a, *z)).map_or(&[][..], Vec::as_slice);
        let (most, all) = (left[*a].max(came[*z]), list.len() + same.len());
        let kinds = list.iter().map(|x| &from(x.1).sound).chain(same).collect::<HashSet<_>>().len();
        // 單曲只有兩種長度（本曲與伴奏一樣長）：要一首不差、大小都差不多，每一首也都還有一項文字沒改
        let single = |(n, o): &(usize, usize)| {
            let (a, b) = (from(*o), to(*n));
            a.size_near(b) && (a.title == b.title || a.who == b.who || a.album == b.album)
        };
        let whole = kinds >= 3 && all * 4 >= (most + same.len()) * 3 || kinds == 2 && list.len() == most && left[*a] == came[*z] && list.iter().all(single);
        hit.extend(list.iter().filter(|(n, o)| whole || (a == z || list.len() == most) && from(*o).sure(to(*n))).map(|(n, o)| (a != z, *n, *o)));
    }
    // 留在原本資料夾的優先；其他的有兩個可能就不猜
    let (stay, away): (Vec<_>, Vec<_>) = hit.into_iter().partition(|x| !x.0);
    let mut sure: Vec<(usize, usize)> = stay.into_iter().map(|x| (x.1, x.2)).collect();
    let (n, o): (HashSet<usize>, HashSet<usize>) = sure.iter().copied().unzip();
    let away: Vec<(usize, usize)> = away.into_iter().map(|x| (x.1, x.2)).filter(|x| !n.contains(&x.0) && !o.contains(&x.1)).collect();
    let mut seen: (HashMap<usize, usize>, HashMap<usize, usize>) = Default::default();
    away.iter().for_each(|x| { *seen.0.entry(x.0).or_default() += 1; *seen.1.entry(x.1).or_default() += 1; });
    sure.extend(away.iter().filter(|x| seen.0[&x.0] == 1 && seen.1[&x.1] == 1));
    Ok(split(fresh, gone, sure))
}

// ---------- 套用 ----------

fn begin(db: &mut Connection) -> Result<rusqlite::Transaction<'_>> {
    db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(err)
}

/// 一次少這麼多，比較像是磁碟或資料夾出了問題，不像使用者刪的。
fn too_many(gone: usize, all: usize) -> bool {
    gone >= all || gone >= 100 && gone * 10 > all * 3
}

/// 音樂資料夾裡的檔案，在新位置各是哪個路徑。
fn moved(db: &Connection, from: &str, to: &str) -> Result<Vec<(Old, String)>> {
    let (from, to) = (normpath(from), normpath(to));
    let cut = from.trim_end_matches(MAIN_SEPARATOR).len();
    Ok(under(db, &from)?.into_iter().map(|x| { let new = format!("{}{}", to.trim_end_matches(MAIN_SEPARATOR), &x.path[cut..]); (x, new) }).collect())
}

/// 這個音樂資料夾有幾首，新位置找得到幾首。
pub fn look(db: &Connection, from: &str, to: &str) -> Result<(usize, usize)> {
    let list = moved(db, from, to)?;
    Ok((list.len(), list.iter().filter(|x| Path::new(cue::real(&x.1)).is_file()).count()))
}

/// 整個音樂資料夾換到別的位置：檔案沒有變，不必重讀。之後要完整掃描一次，索引才會跟上；那之前關掉也接得下去。
pub fn relocate(db_path: &Path, roots: &[String], from: &str, to: &str) -> Result<()> {
    let (a, z) = (normpath(from), normpath(to));
    if a == z {
        return Ok(());
    }
    if within(&a, &z) || within(&z, &a) {
        return Err("新位置不能在原本的資料夾裡面，也不能包住它".into());
    }
    let mut want: Vec<String> = Vec::new();
    for r in roots {
        let r = if normpath(r) == a { to.to_string() } else { r.clone() };
        if !want.contains(&r) {
            want.push(r);
        }
    }
    let mut db = open(db_path)?;
    let tx = begin(&mut db)?;
    let run = || -> Result<()> {
        // 新位置已經掃描過的留給掃描：舊的那份會當成拿掉的資料夾，紀錄接到新的那份
        let mut have = tx.prepare("SELECT EXISTS(SELECT 1 FROM files WHERE path=?)").map_err(err)?;
        let mut list = Vec::new();
        for (old, path) in moved(&tx, &a, &z)? {
            if !have.query_row([&path], |r| r.get::<_, bool>(0)).map_err(err)? {
                list.push(Move { to: Found { path, mtime: old.mtime, size: old.size }, old, tags: None });
            }
        }
        carry(&tx, &list).map_err(err)?;
        for m in &list {
            tx.prepare_cached("INSERT OR IGNORE INTO lb_todo VALUES('file',?)").map_err(err)?.execute([m.old.id]).map_err(err)?;
        }
        let cut = a.trim_end_matches(MAIN_SEPARATOR).len();
        let there = |p: &str| format!("{}{}", z.trim_end_matches(MAIN_SEPARATOR), &p[cut..]);
        // 讀過的 CUE 跟著走，不必重讀
        let read: Vec<String> = tx.prepare("SELECT folder FROM lb_cue").map_err(err)?.query_map([], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
        for p in read.iter().filter(|p| within(p, &a)) {
            tx.prepare_cached("UPDATE OR REPLACE lb_cue SET folder=? WHERE folder=?").map_err(err)?.execute([&there(p), p]).map_err(err)?;
        }
        crate::tidy::relocate(&tx, &a, &z).map_err(err)?;
        // 以前刪掉的也算在這個資料夾裡，之後放回來才接得上
        let gone: Vec<(String, String)> = tx.prepare("SELECT path FROM lb_gone").map_err(err)?.query_map([], |r| r.get::<_, String>(0)).map_err(err)?
            .collect::<rusqlite::Result<Vec<_>>>().map_err(err)?.into_iter().filter(|p| within(p, &a))
            .map(|p| { let new = there(&p); (p, new) }).collect();
        for (old, new) in &gone {
            if have.query_row([new], |r| r.get::<_, bool>(0)).map_err(err)? {
                continue;
            }
            follow(&tx, &[(old.clone(), new.clone())], false).map_err(err)?;
            tx.prepare_cached("UPDATE OR IGNORE lb_gone SET path=? WHERE path=?").map_err(err)?.execute([new, old]).map_err(err)?;
        }
        lib::kv_set(&tx, "folders", &serde_json::json!(want))
    };
    run()?;
    tx.commit().map_err(err)
}

#[allow(clippy::too_many_arguments)]
fn apply(db: &mut Connection, cache: &Path, roots: &[String], live: &[String], line: &Line, mut d: Diff, o: &Options, full: bool) -> Result<Summary> {
    let mut sum = Summary { total: d.total, lost: d.lost, mounts: std::mem::take(&mut d.trip.mounts), unsure: std::mem::take(&mut d.trip.bad), ..Default::default() };
    let now = lib::now();
    let since = since(db)?;
    // 改了 `files` 就在同一筆交易記下來，做到一半關掉程式也不會漏掉。
    // 觸發程序裡的 OR IGNORE 會被外層的寫法蓋掉，所以自己先看有沒有
    db.execute_batch("CREATE TEMP TRIGGER IF NOT EXISTS i_add AFTER INSERT ON main.files BEGIN INSERT INTO lb_todo SELECT 'file',NEW.id WHERE NOT EXISTS(SELECT 1 FROM lb_todo WHERE kind='file' AND id=NEW.id); END;
        CREATE TEMP TRIGGER IF NOT EXISTS i_set AFTER UPDATE ON main.files BEGIN INSERT INTO lb_todo SELECT 'file',OLD.id WHERE NOT EXISTS(SELECT 1 FROM lb_todo WHERE kind='file' AND id=OLD.id); INSERT INTO lb_todo SELECT 'file',NEW.id WHERE NOT EXISTS(SELECT 1 FROM lb_todo WHERE kind='file' AND id=NEW.id); END;
        CREATE TEMP TRIGGER IF NOT EXISTS i_del AFTER DELETE ON main.files BEGIN INSERT INTO lb_todo SELECT 'file',OLD.id WHERE NOT EXISTS(SELECT 1 FROM lb_todo WHERE kind='file' AND id=OLD.id); END;").map_err(err)?;

    // 一、不必讀檔就認得出來的
    let list = returned(db, &mut d)?;
    if !list.is_empty() {
        let tx = begin(db)?;
        carry(&tx, &list).map_err(err)?;
        tx.commit().map_err(err)?;
    }
    let mut list = moves(db, &mut d, o)?;
    list.extend(swapped(db, &mut d, o)?);
    let tx = begin(db)?;
    carry(&tx, &list).map_err(err)?;
    sum.moved = list.iter().filter(|m| !m.to.path.starts_with(PARKED)).count();
    let moved: Vec<i64> = list.iter().map(|m| m.old.id).collect();
    let any_gone: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM lb_gone)", [], |r| r.get(0)).map_err(err)?;
    if any_gone {
        let mut left = Vec::new();
        for f in std::mem::take(&mut d.new) {
            // 原封不動回來的（磁碟接回來、資料夾重新加入）
            let n = tx.prepare_cached("INSERT OR IGNORE INTO files(id,path,mtime,size,tags,added) SELECT id,path,?2,size,tags,added FROM lb_gone WHERE path=?1 AND size=?3 AND ABS(mtime-?2)<?4").map_err(err)?
                .execute(params![f.path, f.mtime, f.size, NEAR]).map_err(err)?;
            if n == 0 {
                left.push(f);
                continue;
            }
            // 不在的時候音樂資料夾換過位置的，專輯的更正與配對還記在舊的位置
            tx.prepare_cached("INSERT OR REPLACE INTO lb_back SELECT id,album FROM lb_gone WHERE path=?").map_err(err)?.execute([&f.path]).map_err(err)?;
            tx.prepare_cached("DELETE FROM lb_gone WHERE path=?").map_err(err)?.execute([&f.path]).map_err(err)?;
            sum.added += 1;
        }
        d.new = left;
    }
    tx.commit().map_err(err)?;

    // 二、其他的讀 tag
    let mut next = lib::last_id(db)?;
    let mut todo: Vec<(Option<i64>, Found)> = if full {
        // 讀取的順序就是走訪的順序，編號才會和 Python 版相同
        d.new.drain(..).map(|f| (None, f)).chain(d.changed.drain(..).map(|(o, f)| (Some(o.id), f))).collect()
    } else {
        d.changed.drain(..).map(|(o, f)| (Some(o.id), f)).chain(d.new.drain(..).map(|f| (None, f))).collect()
    };
    let total = todo.len();
    let mut fresh: Vec<Fresh> = Vec::new();
    let keep = !d.gone.is_empty() || any_gone;
    let mut blank = Vec::new();
    (o.progress)("tags", 0, total);
    let mut batch: Vec<(usize, String)> = Vec::new();
    // 音樂庫是空的時候，讀到一部分就先建索引，不必等全部讀完才能播
    let early = if d.first { crate::welcome::early(&todo.iter().map(|f| f.1.path.as_str()).collect::<Vec<_>>()) } else { HashSet::new() };
    // 讀不到的（還在寫、剛被拿走、磁碟斷線）不能存成「沒有 tag」，不然以後大小時間都沒變就不會再讀
    let parts = std::mem::take(&mut d.tags);
    let read = |f: &(Option<i64>, Found)| {
        if let Some(t) = parts.get(&f.1.path) {
            return Some(Value::Object(load_tags(t)));
        }
        if line.off(&f.1.path) {
            return None;
        }
        let t = tags::read(Path::new(&f.1.path));
        if tags::unreadable(&t) {
            line.failed(&f.1.path);
            return None;
        }
        Some(t)
    };
    ordered(&todo, o.threads_for(line, todo.iter().map(|x| x.1.path.as_str())), o.stop, read, |i, t| {
        match t {
            Some(t) => {
                // 有版權鎖的讀得到，只是放不出來，不算讀不到
                sum.errors += (t["ok"] != json!(true) && t["dur"].is_null()) as usize;
                sum.added += 1;
                batch.push((i, dumps(&t)));
            }
            None => {
                sum.errors += 1;
                sum.unsure.push(todo[i].1.path.clone());
            }
        }
        // 分批寫入，掃描時最愛與播放紀錄仍存得進去
        if batch.len() >= 400 || i + 1 == total || early.contains(&(i + 1)) {
            let tx = begin(db)?;
            let from = next;
            for (i, t) in batch.drain(..) {
                let (old, f) = &todo[i];
                let id = old.unwrap_or_else(|| { next += 1; next });
                let odd = doubts(&f.path, &load_tags(&t));
                if odd.contains(&true) {
                    blank.push((id, odd));
                }
                tx.prepare_cached("INSERT INTO files(id,path,mtime,size,tags,added) VALUES(?,?,?,?,?,?) ON CONFLICT(path) DO UPDATE SET mtime=excluded.mtime,size=excluded.size,tags=excluded.tags")
                    .map_err(err)?.execute(params![id, f.path, f.mtime, f.size, t, now]).map_err(err)?;
                if old.is_none() && keep {
                    tx.prepare_cached("INSERT OR IGNORE INTO lb_todo VALUES('new',?)").map_err(err)?.execute([id]).map_err(err)?;
                    fresh.push(Fresh { id, file: f.clone(), tags: t });
                }
            }
            if next > from {
                lib::kv_set(&tx, lib::LAST_ID, &json!(next))?;
            }
            tx.commit().map_err(err)?;
        }
        if (i + 1) % 40 == 0 || i + 1 == total {
            (o.progress)("tags", i + 1, total);
        }
        if early.contains(&(i + 1)) {
            index::rebuild(db, roots)?;
            covers(db, cache, line, o, None)?;
            (o.progress)(lib::READY, i + 1, total);
        }
        Ok(())
    })?;
    todo.clear();
    // 中途斷線的整個資料夾記一次就好，連上時會整個比對
    for r in line.lost() {
        sum.unsure.retain(|p| !within(p, r));
        sum.unsure.push(r.clone());
    }

    // 三、讀過之後認得出來的：先比這次不見的，再比以前不見的
    let tx = begin(db)?;
    let mine: Vec<i64> = fresh.iter().map(|f| f.id).collect();
    if full {
        // 上次讀到一半就停下的，那時還沒比對
        let mut q = tx.prepare("SELECT f.id,f.path,COALESCE(f.mtime,0),COALESCE(f.size,-1),COALESCE(f.tags,'') FROM lb_todo t JOIN files f ON f.id=t.id WHERE t.kind='new'").map_err(err)?;
        let had: HashSet<i64> = mine.iter().copied().collect();
        let rows = q.query_map([], |r| Ok(Fresh { id: r.get(0)?, file: Found { path: r.get(1)?, mtime: r.get(2)?, size: r.get(3)? }, tags: r.get(4)? })).map_err(err)?;
        for f in rows {
            let f = f.map_err(err)?;
            if !had.contains(&f.id) {
                fresh.push(f);
            }
        }
    }
    if !fresh.is_empty() && !d.gone.is_empty() {
        let mut gone = Vec::new();
        for x in std::mem::take(&mut d.gone) {
            let t = tags_of(&tx, x.id)?;
            gone.push((x, t));
        }
        let mut pairs = recognise(&mut fresh, &mut gone, 0..3);
        let more = retagged(&tx, &mut fresh, &mut gone, &pairs, &moved)?;
        pairs.extend(more);
        d.gone = gone.into_iter().map(|x| x.0).collect();
        let mut list = Vec::new();
        for (old, new) in pairs {
            tx.execute("DELETE FROM files WHERE id=?", [new.id]).map_err(err)?;
            // 字照舊，由 `reread` 換，用歌名與演出者當鍵的資料才跟得上
            let odd = full && doubts(&new.file.path, &tags_of(&tx, old.id)?)[1..].contains(&true);
            list.push(Move { old, to: new.file, tags: (!odd).then_some(new.tags) });
        }
        carry(&tx, &list).map_err(err)?;
        sum.moved += list.len();
        sum.added = sum.added.saturating_sub(list.len());
    }
    if !fresh.is_empty() && any_gone {
        revive(&tx, &mut fresh)?;
    }

    // 四、真的不見了的
    let gone = held(&tx, live, line, &d, o.confirm, &mut sum)?;
    sum.ids = bury(&tx, &gone, now, since.0)?;
    sum.removed = gone.len();
    if full {
        tx.execute("DELETE FROM lb_todo WHERE kind='new'", []).map_err(err)?;
    } else {
        for id in mine {
            tx.prepare_cached("DELETE FROM lb_todo WHERE kind='new' AND id=?").map_err(err)?.execute([id]).map_err(err)?;
        }
    }
    tx.commit().map_err(err)?;
    o.check()?;
    reread(db, live, &sum.unsure, blank, since, line, o, full)?;

    // 五、索引與封面
    // 變動很多時，整個重建比一張一張重做快
    let left = |kind: &str| lib::ids(db, "SELECT id FROM lb_todo WHERE kind=?", vec![kind.to_string().into()]).map(HashSet::from_iter);
    let (dirty, edited): (HashSet<i64>, HashSet<i64>) = (left("file")?, left("album")?);
    let redo = !index::built(db) || dirty.len() + edited.len() > 5000;
    // 歸類指到的那張已經沒有歌的話，整組都看不到，這時也要再歸一次
    let lost = ["lb_same", "lb_disc"].map(|t| format!("EXISTS(SELECT 1 FROM {t} g LEFT JOIN albums a ON a.id=g.main WHERE COALESCE(a.n,0)=0)")).join(" OR ");
    let lost: bool = db.query_row(&format!("SELECT {lost}"), [], |r| r.get(0)).map_err(err)?;
    sum.redone = redo || full && o.rebuild || lost || dirty.len() + edited.len() > 0;
    let mut albums = Some(HashSet::new());
    if redo || full && o.rebuild {
        (o.progress)("index", 0, 0);
        if redo { index::rebuild(db, roots)? } else { index::recheck(db, roots)?; }
        albums = None;
    } else if sum.redone {
        albums = Some(index::update(db, roots, &dirty, &edited)?);
    }
    if d.first {
        (o.progress)(lib::READY, total, total);
    }
    if full {
        // 縮圖檔不見的，重做
        crate::backup::covers(db, cache).map_err(err)?;
        d.bare = bare(db, None).map_err(err)?;
    }
    if let Some(l) = &mut albums {
        l.extend(d.bare);
    }
    sum.covers = covers(db, cache, line, o, albums.as_ref())?;
    Ok(sum)
}

/// 已經用現在的方法讀過、結果還是一樣可疑的檔案（編號），順序同 `doubts`。之後不再試；改了讀法時換一個名稱，就會全部再試一次。
const READ: [&str; 3] = ["lb_bare1", "lb_code1", "lb_more1"];

/// 存著的一首：編號、路徑、標籤。
type Kept = (i64, String, Map<String, Value>);

/// 換成現在的讀法時最後一個編號（到這裡為止是以前讀的），以及名稱可能不完整、還沒重讀的檔案（編號）。只找一次：之後讀到的都是完整的。
const SINCE: &str = "lb_since1";

fn since(db: &Connection) -> Result<(i64, BTreeSet<i64>)> {
    if let Some(v) = lib::kv_get(db, SINCE).and_then(|v| serde_json::from_value(v).ok()) {
        return Ok(v);
    }
    let mut q = db.prepare("SELECT id,tags FROM (SELECT id,path,tags FROM files UNION ALL SELECT id,path,tags FROM lb_gone) WHERE path LIKE '%.mp3' AND typeof(tags)='text'").map_err(err)?;
    let all = q.query_map([], |r| Ok((r.get(0)?, r.get::<_, String>(1)?))).map_err(err)?.collect::<rusqlite::Result<Vec<(i64, _)>>>().map_err(err)?;
    let v = (lib::last_id(db)?, all.into_iter().filter(|x| tags::clipped(&load_tags(&x.1)).next().is_some()).map(|x| x.0).collect());
    lib::kv_set(db, SINCE, &json!(v))?;
    Ok(v)
}

/// 以前讀不到（文字、某些欄位或整個檔案）、認錯編碼、或名稱可能不完整（`since`）的檔案，用現在的方法再讀一次。只看資料庫就知道是哪些，其他檔案不會打開。
/// 不在的磁碟、還在寫的檔案，下次再試。`new` 是這次剛讀過的。
#[allow(clippy::too_many_arguments)]
fn reread(db: &mut Connection, live: &[String], bad: &[String], new: Vec<(i64, [bool; 3])>, mut since: (i64, BTreeSet<i64>), line: &Line, o: &Options, full: bool) -> Result<()> {
    let was: [BTreeSet<i64>; 3] = READ.map(|k| lib::kv_get(db, k).and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default());
    let mut done = was.clone();
    // 認不出編碼的，全部讀完、和旁邊的歌比過才算試過：中途關掉的話下次再來
    let mut unsure: BTreeSet<i64> = new.iter().filter(|x| x.1[1]).map(|x| x.0).collect();
    for i in [0, 2] {
        done[i].extend(new.iter().filter(|x| x.1[i]).map(|x| x.0));
    }
    let save = |db: &Connection, done: &[BTreeSet<i64>; 3]| READ.iter().zip(done).try_for_each(|(k, v)| lib::kv_set(db, k, &json!(v)));
    let away = |p: &str| !live.iter().any(|r| within(p, r)) || bad.iter().any(|b| within(p, b)) || line.off(p) || o.later(p);
    let mut todo: Vec<Kept> = Vec::new();
    if full {
        resheet(db, &away, o)?;
        // 只挑沒有寫演出者與專輯的、有西歐字母（U+0080 到 U+00FF）或半形片假名的、M4A、有好幾個值黏在一起的，以及有一項不是 UTF-8 的，不必每一筆都拆開看
        let mut q = db.prepare("SELECT id,path,t,bare,odd,part,must FROM (SELECT id,path,t,instr(t,'\"artist\":')=0 AND instr(t,'\"album\":')=0 bare,instr(CAST(t AS BLOB),x'C2')>0 OR instr(CAST(t AS BLOB),x'C3')>0 OR instr(CAST(t AS BLOB),x'EFBD')>0 OR instr(CAST(t AS BLOB),x'EFBE')>0 odd,
            path LIKE '%.m4a' OR instr(t,'\\u0000')>0 part,instr(t,'utf-8')>0 OR id IN (SELECT value FROM json_each(?)) must FROM (SELECT id,path,COALESCE(tags,'') t FROM files)) WHERE bare OR odd OR part OR must ORDER BY id").map_err(err)?;
        let mut rows = q.query([json!(since.1).to_string()]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let (id, path): (i64, String) = (r.get(0).map_err(err)?, r.get(1).map_err(err)?);
            let flags: [bool; 3] = [r.get(3).map_err(err)?, r.get(4).map_err(err)?, r.get(5).map_err(err)?];
            if !r.get::<_, bool>(6).map_err(err)? && !flags.iter().zip(&done).any(|(f, done)| *f && !done.contains(&id)) || cue::is_part(&path) || away(&path) {
                continue;
            }
            let t = load_tags(&r.get::<_, String>(2).map_err(err)?);
            // 現在的讀法不會再有 `torn`，所以不必記試過了
            if tags::torn(&t) || since.1.contains(&id) || doubts(&path, &t).iter().zip(&done).any(|(odd, done)| *odd && !done.contains(&id)) {
                todo.push((id, path, t));
            }
        }
        // 已經沒有的編號不必一直記著
        let all: HashSet<i64> = lib::ids(db, "SELECT id FROM files UNION SELECT id FROM lb_gone", vec![])?.into_iter().collect();
        done.iter_mut().for_each(|d| d.retain(|i| all.contains(i)));
        since.1.retain(|i| all.contains(i));
    }
    let picked = if todo.is_empty() { None } else { picked(db, PICKED) };
    let end = |db: &mut Connection, mut done: [BTreeSet<i64>; 3], mut unsure: BTreeSet<i64>| {
        unsure.extend(stirred(db, &done[1])?);
        beside(db, &unsure)?;
        done[1].extend(unsure);
        if done == was { Ok(()) } else { save(db, &done) }
    };
    if todo.is_empty() {
        return end(db, done, unsure);
    }
    let total = todo.len();
    let (mut n, mut batch) = (0, Vec::new());
    let (sure, mut met): (HashSet<i64>, HashSet<String>) = (todo.iter().filter(|x| doubts(&x.1, &x.2).contains(&true)).map(|x| x.0).collect(), HashSet::new());
    (o.progress)("tags", 0, total);
    let read = |x: &Kept| {
        let t = (!line.off(&x.1)).then(|| tags::read(Path::new(&x.1)))?;
        if tags::unreadable(&t) {
            line.failed(&x.1);
            return None;
        }
        Some(t)
    };
    ordered(&todo, o.threads_for(line, todo.iter().map(|x| x.1.as_str())), o.stop, read, |i, t| {
        if let Some(t) = t {
            batch.push((i, t));
        }
        if batch.len() >= 400 || i + 1 == total {
            let mut list = Vec::new();
            for (i, t) in batch.drain(..) {
                let (id, path, old) = &todo[i];
                let now = t.as_object().unwrap_or(old);
                // 仍然可疑的，下次還是會被挑出來，所以記著；什麼都沒補到的完全不動
                let odd = doubts(path, now);
                done[0].extend(odd[0].then_some(*id));
                unsure.extend(odd[1].then_some(*id));
                done[2].extend(odd[2].then_some(*id));
                since.1.remove(id);
                let same = |k: &str| now.get(k).unwrap_or(&Value::Null) == old.get(k).unwrap_or(&Value::Null);
                // 剛好這麼長、其實完整的不動；看起來沒有問題的，是上次讀不到的同一張（見下面）
                let mut cut = tags::clipped(old).peekable();
                let whole = !tags::torn(old) && !doubts(path, old).contains(&true) && cut.peek().is_some() && cut.all(same);
                if now == old || whole || tags::bare(now) && (!tags::bare(old) || !tags::torn(old) && ["title", "track", "disc"].iter().all(|k| same(k))) {
                    continue;
                }
                list.push((*id, path.clone(), dumps(&t)));
                // 同一張裡看起來沒有問題的 MP3 也要讀：有的看 APE、有的只看 ID3v1 的話，曲號、片號與專輯名稱會對不起來
                let more = !same("album") || now.iter().any(|(k, v)| !v.is_null() && old.get(k).is_none_or(Value::is_null));
                for (id, path, old) in if more { mates(db, path, old, &mut met)? } else { Vec::new() } {
                    let t = if sure.contains(&id) { continue } else if away(&path) { None } else { Some(tags::read(Path::new(&path))).filter(|t| !tags::unreadable(t)) };
                    match t {
                        // 現在讀不到的，下次再讀
                        None => drop(since.1.insert(id)),
                        Some(t) if t.as_object() != Some(&old) => list.push((id, path, dumps(&t))),
                        _ => {}
                    }
                }
            }
            n += list.len();
            let tx = begin(db)?;
            renew(&tx, &list, picked.as_ref())?;
            save(&tx, &done)?;
            lib::kv_set(&tx, SINCE, &json!(since))?;
            tx.commit().map_err(err)?;
        }
        if (i + 1) % 40 == 0 || i + 1 == total {
            (o.progress)("tags", i + 1, total);
        }
        Ok(())
    })?;
    if n > 0 {
        crate::log(&format!("補上以前讀不到的標籤：{n} 首"));
    }
    end(db, done, unsure)
}

/// 和這一首同一個資料夾、存著的專輯名稱也相同的 MP3。看過的（`met`）不再找。
fn mates(db: &Connection, path: &str, t: &Map<String, Value>, met: &mut HashSet<String>) -> Result<Vec<Kept>> {
    let (dir, album) = (dir(path), t.get("album").and_then(Value::as_str).unwrap_or_default());
    if tags::ext(path) != "mp3" || !met.insert(json!([dir, album]).to_string()) {
        return Ok(Vec::new());
    }
    let mut q = db.prepare_cached("SELECT id,path,tags FROM files WHERE path>=?1 AND path<?1||char(1114111) AND instr(substr(path,length(?1)+1),?2)=0 AND path LIKE '%.mp3'
        AND CASE WHEN json_valid(tags) THEN COALESCE(tags->>'$.album','') END=?3").map_err(err)?;
    let r = q.query_map(params![dir, MAIN_SEPARATOR.to_string(), album], |r| Ok((r.get(0)?, r.get(1)?, load_tags(&r.get::<_, String>(2)?)))).map_err(err)?.collect::<rusqlite::Result<_>>();
    r.map_err(err)
}

/// 資料夾的部分，連同最後的分隔符號。
fn dir(p: &str) -> &str {
    &p[..p.len() - base(p).len()]
}

/// 試過、還是認不出編碼的歌裡，自己或旁邊（範圍同 `beside`）這次有變動的。
/// 一首一首加進來、搬來的專輯，後來的可能才認得出來；沒有再比一次的話，先來的會一直自己一張。
fn stirred(db: &Connection, tried: &BTreeSet<i64>) -> Result<Vec<i64>> {
    if tried.is_empty() {
        return Ok(Vec::new());
    }
    let mut q = db.prepare("SELECT path FROM files WHERE id IN (SELECT id FROM lb_todo WHERE kind='file')").map_err(err)?;
    let new: Vec<String> = q.query_map([], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let near: HashSet<&str> = new.iter().flat_map(|p| p.match_indices(MAIN_SEPARATOR).map(|(i, _)| &p[..=i])).collect();
    let mut q = db.prepare("SELECT id,path FROM files WHERE id IN (SELECT value FROM json_each(?))").map_err(err)?;
    let old: Vec<(i64, String)> = q.query_map([json!(tried).to_string()], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    Ok(old.into_iter().filter(|x| near.contains(dir(&x.1))).map(|x| x.0).collect())
}

/// 字太少、單獨看認不出編碼的，和同一個資料夾（連同底下的）裡別的歌比。不然一張專輯有幾首讀得對、幾首還是亂碼，會拆成兩張。
fn beside(db: &mut Connection, ids: &BTreeSet<i64>) -> Result<()> {
    let mut list = Vec::new();
    // 每個資料夾裡寫過的名稱
    let mut names: HashMap<String, HashSet<String>> = HashMap::new();
    for &id in ids {
        let Some(path) = db.prepare_cached("SELECT path FROM files WHERE id=?").map_err(err)?.query_row([id], |r| r.get::<_, String>(0)).optional().map_err(err)? else { continue };
        let near = match names.entry(dir(&path).into()) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let mut q = db.prepare_cached("SELECT COALESCE(tags,'') FROM files WHERE path>=?1 AND path<?1||char(1114111)").map_err(err)?;
                let all = q.query_map([dir(&path)], |r| r.get::<_, String>(0)).map_err(err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(err)?;
                e.insert(all.iter().flat_map(|t| tags::foreign(&load_tags(t), &[]).map(str::to_string).collect::<Vec<_>>()).collect())
            }
        };
        let t = tags::hinted(&path, &tags_of(db, id)?, |s| near.contains(s));
        if let Some(t) = t.filter(|t| !tags::unreadable(t)) {
            list.push((id, path, dumps(&t)));
        }
    }
    if list.is_empty() {
        return Ok(());
    }
    let picked = picked(db, PICKED);
    let tx = begin(db)?;
    renew(&tx, &list, picked.as_ref())?;
    tx.commit().map_err(err)
}

/// 重讀之後要跟著走的：選過的歌詞、調過的歌詞時間、人物的手動配對。
const PICKED: &str = "'lyrics','shift','person'";

/// 這些檔案（編號、路徑、新的標籤）沒有變，只是文字讀得比以前對：編號與路徑不動，用歌名、專輯、人名當鍵的資料跟著換。
fn renew(db: &Connection, list: &[(i64, String, String)], picked: Option<&HashSet<String>>) -> Result<()> {
    // 專輯的鍵各換成了哪些
    let mut keys: HashMap<String, BTreeSet<String>> = HashMap::new();
    let (mut turned, mut from) = (Vec::new(), Vec::new());
    for (id, path, t) in list {
        let old: String = db.prepare_cached("SELECT COALESCE(tags,'') FROM files WHERE id=?").map_err(err)?.query_row([id], |r| r.get(0)).map_err(err)?;
        let key = index::plain(path, &old).1;
        keys.entry(key.clone()).or_default().insert(index::plain(path, t).1);
        from.push(key);
        turned.push(Turn { id: *id, from: path.clone(), old, to: path.clone(), new: t.clone() });
        db.prepare_cached("UPDATE files SET tags=? WHERE id=?").map_err(err)?.execute(params![t, id]).map_err(err)?;
        // 讀音也在同一個標籤裡，之後會自己補
        db.prepare_cached("DELETE FROM yomi WHERE path=?").map_err(err)?.execute([path]).map_err(err)?;
    }
    // 原本併成一張的分成好幾張、或那張還有歌沒重讀的：重建索引時再決定更正跟著哪一張（見 `index::rekey`）
    for (x, from) in turned.iter().zip(&from) {
        db.prepare_cached("INSERT OR IGNORE INTO lb_todo SELECT 'read',album_id FROM tracks t WHERE id=?1 AND album_id IS NOT NULL AND (?2 OR EXISTS(SELECT 1 FROM tracks o WHERE o.album_id=t.album_id
            AND NOT EXISTS(SELECT 1 FROM lb_todo d WHERE d.kind='file' AND d.id=o.id)))").map_err(err)?.execute(params![x.id, keys[from].len() > 1]).map_err(err)?;
    }
    let was = songs(db, &turned, false)?;
    respell(db, &turned, was, picked)?;
    // 換成同一個名稱的一次換好：被併進別張的、復原紀錄裡的，重建索引時不會跟著走
    keys.retain(|old, new| new.len() == 1 && !new.contains(old));
    if !keys.is_empty() {
        crate::tidy::rekey(db, true, &|k| keys.get(k)?.first().cloned()).map_err(err)?;
    }
    Ok(())
}

/// 同一首歌換了寫法：編號，原本的路徑與標籤，現在的路徑與標籤。
struct Turn { id: i64, from: String, old: String, to: String, new: String }

/// 這幾首調過的時間、選過的歌詞用什麼當鍵：畫面上的歌名、演出者與長度，要看現在的更正；沒有更正時的也算，復原之後會用到。`now` 是換了之後的寫法。
fn songs(db: &Connection, list: &[Turn], now: bool) -> Result<Vec<String>> {
    let edits = [crate::edit::Edits::load(db).map_err(err)?, Default::default()];
    Ok(list.iter().flat_map(|x| edits.iter().map(move |e| {
        let (path, t) = if now { (&x.to, &x.new) } else { (&x.from, &x.old) };
        let (title, artist) = index::shown(x.id, path, t, e);
        crate::ext::local::song_key(&title, &artist, load_tags(t).get("dur").and_then(Value::as_f64).unwrap_or(0.0))
    })).collect())
}

/// 換了寫法之後，用人名、專輯名稱與歌名記的資料跟著換。`was` 是換之前的 `songs`。
fn respell(db: &Connection, list: &[Turn], was: Vec<String>, picked: Option<&HashSet<String>>) -> Result<()> {
    // 原本的人名（鍵）各換成了誰；分得出來的才有
    let mut who: BTreeMap<String, BTreeMap<String, index::Was>> = BTreeMap::new();
    for x in list {
        for (a, z) in index::again(&x.old, &x.new) {
            who.entry(crate::names::key(&a)).or_default().insert(crate::names::key(&z.0), z);
        }
    }
    rename(db, who, picked)?;
    relist(db, list).map_err(err)?;
    // 演出者的名稱可能更正過，所以在人名之後
    for (z, a) in was.into_iter().zip(songs(db, list, true)?) {
        if a != z && picked.is_none_or(|p| p.contains(&z)) {
            db.prepare_cached("INSERT INTO lb_rekey VALUES(?,?)").map_err(err)?.execute([z, a]).map_err(err)?;
        }
    }
    Ok(())
}

/// 智慧清單裡照名稱比的條件（專輯、曲風）跟著換成新的寫法。
/// 換成不只一種的不動；還有別的歌也這樣寫時也不動，除非是亂碼：那些只是還沒重讀。
fn relist(db: &Connection, turned: &[Turn]) -> rusqlite::Result<()> {
    let named = |f: &str, path: &str, t: &str| match f {
        "album" => vec![index::plain(path, t).2],
        _ => genres(load_tags(t).get("genre").and_then(Value::as_str).unwrap_or_default()).map(str::to_string).collect(),
    };
    // 每個欄位只看一次：原本的寫法（比對用的）、新的寫法、原本是不是亂碼
    let mut known: HashMap<String, Vec<(String, String, bool)>> = HashMap::new();
    let list: Vec<(i64, String)> = db.prepare("SELECT id,rule FROM pl_list WHERE typeof(rule)='text'")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    for (id, rule) in list {
        let Ok(mut v) = serde_json::from_str::<Value>(&rule) else { continue };
        let mut hit = false;
        for c in v["rules"].as_array_mut().into_iter().flatten() {
            let (Some(f), Some(own)) = (c["f"].as_str().filter(|f| ["album", "genre"].contains(f)), c["v"].as_str().map(norm)) else { continue };
            let all = known.entry(f.into()).or_insert_with(|| turned.iter().flat_map(|x| {
                let (a, z) = (named(f, &x.from, &x.old), named(f, &x.to, &x.new));
                let (same, odd) = (a.len() == z.len(), tags::misread(&x.from, &load_tags(&x.old)));
                a.into_iter().zip(z).filter(move |_| same).map(move |(a, z)| (norm(&a), z, odd && !a.is_ascii()))
            }).collect());
            let (to, odd): (BTreeSet<&String>, Vec<bool>) = all.iter().filter(|x| x.0 == own).map(|x| (&x.1, x.2)).unzip();
            let Some(new) = to.first().filter(|n| to.len() == 1 && norm(n) != own) else { continue };
            if !odd.contains(&true) {
                let mut q = db.prepare(&format!("SELECT path,tags FROM files WHERE json_valid(tags) GROUP BY tags->>'$.{f}'"))?;
                let rest = q.query_map([], |r| Ok(named(f, &r.get::<_, String>(0)?, &r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
                if rest.iter().flatten().any(|n| norm(n) == own) {
                    continue;
                }
            }
            c["v"] = json!(new);
            hit = true;
        }
        if hit {
            db.execute("UPDATE pl_list SET rule=? WHERE id=?", params![v.to_string(), id])?;
        }
    }
    Ok(())
}

/// 人名換了寫法的，使用者對他做過的都跟著走（見 `renamed`）；換成不只一個人時不動。
fn rename(db: &Connection, who: BTreeMap<String, BTreeMap<String, index::Was>>, picked: Option<&HashSet<String>>) -> Result<()> {
    let hit = |k: &str| picked.is_none_or(|p| p.contains(k));
    let known = renamed::known(db)?;
    let (mut list, mut albums) = (Vec::new(), HashSet::new());
    for (old, mut new) in who {
        let Some((key, (name, all))) = new.pop_first().filter(|x| new.is_empty() && x.0 != old) else { continue };
        let x = Renamed { old, name, sure: false, all };
        // 連著別人的（「くろむ【CV：東山奈央】」）也跟著，本人自己選過時不換
        if hit(&x.old) && (x.others().is_empty() || !hit(&key)) {
            db.prepare_cached("INSERT INTO lb_rekey VALUES(?,?)").and_then(|mut q| q.execute([&x.old, &key])).map_err(err)?;
        }
        if known.contains(&x.old) {
            crate::edit::albums_of(db, &Default::default(), &x.old, &mut albums)?;
        }
        list.push(x);
    }
    if !list.iter().any(|x| known.contains(&x.old)) {
        return Ok(());
    }
    // 自己填了這個名字的、併進來的歌沒有重讀，畫面上也要換成對的
    let albums = albums.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    db.execute(&format!("INSERT OR IGNORE INTO lb_todo SELECT 'album',id FROM albums WHERE id IN ({albums})"), []).map_err(err)?;
    // 重讀過的都記在 `lb_todo`；剩下的要標籤裡真的寫著舊的名字才算。沒有人動過的不必看，整理索引時自己會換
    let left = |old: &str| {
        if !known.contains(old) {
            return Ok(true);
        }
        let mut q = db.prepare_cached("SELECT f.path,COALESCE(f.tags,'') FROM people p JOIN credits c ON c.person_id=p.id OR c.char_id=p.id JOIN files f ON f.id=c.track_id WHERE p.key=? AND NOT EXISTS(SELECT 1 FROM lb_todo d WHERE d.kind='file' AND d.id=c.track_id)").map_err(err)?;
        let mut rows = q.query([old]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            if index::plain(&r.get::<_, String>(0).map_err(err)?, &r.get::<_, String>(1).map_err(err)?).0.iter().any(|n| crate::names::key(n) == old) {
                return Ok(true);
            }
        }
        Ok(false)
    };
    renamed::follow(db, &known, &list, &left)?;
    renamed::lyrics(db, &format!("t.album_id IN ({albums}) AND NOT EXISTS(SELECT 1 FROM lb_todo d WHERE d.kind='file' AND d.id=t.id)"), &hit)
}

/// 以前分好的整軌：字像是認錯編碼的，重讀一次 CUE；其他的只換記號，檔案不會打開（本來就是 UTF-8 的只看 CUE）。
fn resheet(db: &mut Connection, away: &dyn Fn(&str) -> bool, o: &Options) -> Result<()> {
    let list: Vec<(String, String, String)> = db.prepare("SELECT folder,sig,val FROM lb_cue WHERE typeof(folder)='text' AND typeof(sig)='text' AND typeof(val)='text'").map_err(err)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let read = |val: &str| serde_json::from_str::<cue::Cuts>(val).unwrap_or_default();
    let (odd, mut fine): (Vec<_>, Vec<_>) = list.into_iter().filter(|x| dated(&x.1).is_some() && !away(&x.0)).partition(|x| cue::doubt(&read(&x.2)));
    let picked = if odd.is_empty() { None } else { picked(db, PICKED) };
    let mark = "UPDATE lb_cue SET sig=? WHERE folder=?";
    for (dir, sig, val) in odd {
        o.check()?;
        let (mut audio, mut cues) = (Vec::new(), Vec::new());
        walk(&dir, false, &mut Trip::default(), o.stop, |_, a, c| { (audio, cues) = (a, c); true });
        // 剛剛又變了、或現在打不開的，下次再看
        if Some(digest(&audio, &cues).as_str()) != dated(&sig) {
            continue;
        }
        if cues.iter().all(|f| cue::bytes(Path::new(&f.path)).is_some_and(|b| std::str::from_utf8(&b).is_ok())) {
            fine.push((dir, sig, val));
            continue;
        }
        let Some(plan) = cut(db, &dir, &audio, &cues) else { continue };
        // 只換字；首數不同的（曲名對上旁邊分好的檔案）照舊，原有的歌不能不見
        let songs = |c: &cue::Cuts| c.iter().map(|x| (x.0.clone(), x.1.iter().map(|s| s.0).collect::<Vec<_>>())).collect::<Vec<_>>();
        let was = read(&val);
        if plan.cuts == was || songs(&plan.cuts) != songs(&was) {
            fine.push((dir, sig, val));
            continue;
        }
        let tx = begin(db)?;
        let mut list = Vec::new();
        for f in &audio {
            for (i, t) in plan.cuts.get(base(&f.path)).into_iter().flatten() {
                let (path, t) = (cue::part(&f.path, *i), dumps(t));
                if let Some(x) = known(&tx, "path=?", &[&path])?.first() {
                    tx.prepare_cached("UPDATE files SET size=? WHERE id=?").map_err(err)?.execute([cue::size(f.size, &t), x.id]).map_err(err)?;
                    list.push((x.id, path, t));
                }
            }
        }
        renew(&tx, &list, picked.as_ref())?;
        tx.execute("UPDATE lb_cue SET val=? WHERE folder=?", params![serde_json::to_string(&plan.cuts).map_err(err)?, dir]).map_err(err)?;
        tx.execute(mark, [&sheet(dated(&sig).unwrap_or_default()), &dir]).map_err(err)?;
        tx.commit().map_err(err)?;
    }
    if !fine.is_empty() {
        let tx = begin(db)?;
        for (dir, sig, _) in &fine {
            tx.prepare_cached(mark).map_err(err)?.execute([&sheet(dated(sig).unwrap_or_default()), dir]).map_err(err)?;
        }
        tx.commit().map_err(err)?;
    }
    Ok(())
}

/// 線上資料裡使用者自己選過的：歌詞與歌詞時間（歌的鍵），專輯或人物的配對（專輯、人物的鍵）。讀不到時是 None，當作每一個都有。
fn picked(db: &Connection, kinds: &str) -> Option<HashSet<String>> {
    let file = crate::ext::store::path_for(Path::new(db.path()?));
    if !file.exists() {
        return Some(HashSet::new());
    }
    let ext = Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let mut q = ext.prepare(&format!("SELECT key FROM x_item WHERE kind IN ({kinds}) AND by='user'")).ok()?;
    let r = q.query_map([], |r| r.get(0)).ok()?.collect::<rusqlite::Result<_>>().ok();
    r
}

/// 以前不見的檔案換了地方出現：接回編號與紀錄。
fn revive(db: &Connection, fresh: &mut Vec<Fresh>) -> Result<()> {
    let mut old: HashMap<i64, (Old, Map<String, Value>)> = HashMap::new();
    for x in fresh.iter() {
        let mut q = db.prepare_cached("SELECT id,path,mtime,size,tags FROM lb_gone WHERE size=? OR path=?").map_err(err)?;
        let rows = q.query_map(params![x.file.size, x.file.path], |r| Ok((Old { id: r.get(0)?, path: r.get(1)?, mtime: r.get(2)?, size: r.get(3)? }, r.get::<_, Option<String>>(4)?.unwrap_or_default()))).map_err(err)?;
        for r in rows {
            let (o, t) = r.map_err(err)?;
            old.entry(o.id).or_insert_with(|| (o, load_tags(&t)));
        }
    }
    // 內容完全相同的先認；剩下的，同一個路徑換了內容，還是同一個位置
    let mut old: Vec<_> = old.into_values().collect();
    old.sort_by_key(|x| x.0.id);
    let mut pairs = recognise(fresh, &mut old, 0..1);
    let at: HashMap<String, usize> = old.iter().enumerate().map(|(i, x)| (x.0.path.clone(), i)).collect();
    let (here, mut rest): (Vec<Fresh>, Vec<Fresh>) = std::mem::take(fresh).into_iter().partition(|f| at.contains_key(&f.file.path));
    let mut old: Vec<Option<_>> = old.into_iter().map(Some).collect();
    pairs.extend(here.into_iter().filter_map(|f| Some((old[at[&f.file.path]].take()?.0, f))));
    let mut old: Vec<_> = old.into_iter().flatten().collect();
    pairs.extend(recognise(&mut rest, &mut old, 1..3));
    let mut list = Vec::new();
    for (o, f) in pairs {
        let (added, album): (Option<f64>, Option<String>) = db.query_row("DELETE FROM lb_gone WHERE id=? RETURNING added,album", [o.id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?;
        if db.execute("UPDATE OR IGNORE files SET id=?,added=COALESCE(?,added),tags=? WHERE id=?", params![o.id, added, f.tags, f.id]).map_err(err)? > 0 {
            db.execute("INSERT OR REPLACE INTO lb_back VALUES(?,?)", params![o.id, album]).map_err(err)?;
        }
        list.push((o.path, f.file.path));
    }
    // 換了內容但路徑沒變的，紀錄本來就在
    list.retain(|x| x.0 != x.1);
    follow(db, &list, false).map_err(err)
}

/// 少太多的留著；回傳可以拿掉的。
fn held(db: &Connection, live: &[String], line: &Line, d: &Diff, confirm: bool, sum: &mut Summary) -> Result<Vec<Old>> {
    let dropped: HashSet<i64> = d.dropped.iter().copied().collect();
    let away = |x: &Old| dropped.contains(&x.id) || x.path.starts_with(PARKED);
    let mut out: Vec<Old> = d.gone.iter().filter(|x| away(x)).cloned().collect();
    let mut rest: Vec<&Old> = d.gone.iter().filter(|x| !away(x)).collect();
    for root in live {
        let (here, other): (Vec<&Old>, Vec<&Old>) = rest.into_iter().partition(|x| within(&x.path, root));
        rest = other;
        if here.is_empty() {
            continue;
        }
        // 就算使用者確認過，資料夾這時候又不見了也不動
        let off = line.failed(root);
        // 以前把 Mac 留下的 `._歌名` 也收成歌，現在不列了。它們不是使用者的歌，不該算進去嚇人
        let (junk, here): (Vec<&Old>, Vec<&Old>) = here.into_iter().partition(|x| !off && tags::beside(cue::real(&x.path)));
        out.extend(junk.into_iter().cloned());
        if here.is_empty() {
            continue;
        }
        let all = under(db, root)?.iter().filter(|x| !tags::beside(cue::real(&x.path))).count();
        if off || !confirm && too_many(here.len(), all) {
            sum.held += here.len();
            // 平均挑幾首，之後看它們回來了沒
            sum.waiting.extend(here.iter().step_by(here.len().div_ceil(8)).map(|x| cue::real(&x.path).to_string()));
        } else {
            out.extend(here.into_iter().cloned());
        }
    }
    Ok(out)
}

/// 不見的檔案各由哪一份接手。
#[derive(Default)]
struct Heirs<'a> {
    /// 原本的路徑、接手的路徑
    list: Vec<(String, String)>,
    /// 連編號一起接的：原本的編號 → 接手那份的
    ids: HashMap<i64, i64>,
    /// 已經有人接的：那一份的編號 → `list` 的第幾筆、接的是誰
    used: HashMap<i64, (usize, &'a Old)>,
    /// 確定是同一首的，紀錄到了哪一份：原本的編號、那一份的
    to: Vec<(i64, i64)>,
}

impl<'a> Heirs<'a> {
    fn take(&mut self, db: &Connection, x: &'a Old, id: i64, path: String) -> Result<()> {
        self.used.insert(id, (self.list.len(), x));
        // 那一份是後來才有、還沒用過的：連編號一起接，更正與配對才會跟著專輯走
        if id > x.id && !touched(db, id, &path)? {
            self.ids.insert(x.id, id);
        }
        self.list.push((x.path.clone(), path));
        Ok(())
    }
}

/// 內容相同的另一份。
#[derive(Clone)]
struct Twin {
    /// 路徑結尾有幾段相同
    near: usize,
    /// 還沒和舊檔案比對過的新檔案
    new: bool,
    added: f64,
    id: i64,
    path: String,
}

/// 這一份或所在的專輯有沒有使用者自己的紀錄。
fn touched(db: &Connection, id: i64, path: &str) -> Result<bool> {
    db.prepare_cached("SELECT EXISTS(SELECT 1 FROM likes WHERE path=?1) OR EXISTS(SELECT 1 FROM plays WHERE path=?1) OR EXISTS(SELECT 1 FROM pl_heard WHERE path=?1) OR EXISTS(SELECT 1 FROM taste WHERE path=?1) OR EXISTS(SELECT 1 FROM lb_mute WHERE path=?1) OR EXISTS(SELECT 1 FROM lb_edit WHERE kind='track' AND key=?1)
        OR EXISTS(SELECT 1 FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=?2 AND (EXISTS(SELECT 1 FROM lb_edit WHERE kind='album' AND key=a.key) OR EXISTS(SELECT 1 FROM lb_edition WHERE key=a.key) OR EXISTS(SELECT 1 FROM lb_box WHERE key=a.key)))")
        .map_err(err)?.query_row(params![path, id], |r| r.get(0)).map_err(err)
}

/// 所在的專輯有沒有使用者自己的資料：更正、手動配對（`matched`，讀不到時當作有），`version` 時也看版本。
fn own_album(db: &Connection, id: i64, matched: Option<&HashSet<String>>, version: bool) -> Result<bool> {
    let r: Option<(String, bool)> = db.prepare_cached("SELECT a.key,EXISTS(SELECT 1 FROM lb_edit WHERE kind='album' AND key=a.key) OR ?2 AND (EXISTS(SELECT 1 FROM lb_edition WHERE key=a.key AND (grp IS NOT NULL OR main IS NOT NULL)) OR EXISTS(SELECT 1 FROM lb_box WHERE key=a.key)) FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=?1")
        .map_err(err)?.query_row(params![id, version], |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(err)?;
    Ok(r.is_some_and(|(key, own)| own || matched.is_none_or(|m| m.contains(&key))))
}

/// 記進 `lb_gone` 再拿掉。別處還有一模一樣的檔案時（先複製、後刪除，或音樂資料夾換了位置），紀錄接到那一份。
/// 回傳接手的那幾份換掉的編號：原本的、之後的。
fn bury(db: &Connection, gone: &[Old], now: f64, since: i64) -> Result<HashMap<i64, i64>> {
    let ids: HashSet<i64> = gone.iter().map(|x| x.id).collect();
    let mut matched: Option<Option<HashSet<String>>> = None;
    let (mut all, mut again) = (Vec::new(), Again::new());
    for x in gone {
        let same: Vec<(Twin, f64)> = db.prepare_cached("SELECT id,path,EXISTS(SELECT 1 FROM lb_todo t WHERE t.kind='new' AND t.id=files.id),COALESCE(added,0),COALESCE(mtime,0) FROM files WHERE size=? AND id<>? LIMIT 51").map_err(err)?
            .query_map([x.size, x.id], |r| Ok((Twin { near: 0, id: r.get(0)?, path: r.get(1)?, new: r.get(2)?, added: r.get(3)? }, r.get(4)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
        if same.is_empty() || same.len() > 50 {
            continue;
        }
        let own = tags_of(db, x.id)?;
        let me = traces(&x.path, x.size, &own)[0].take();
        let (mut twins, mut sure) = (Vec::new(), Vec::new());
        for (mut twin, mtime) in same.into_iter().filter(|s| !ids.contains(&s.0.id)) {
            let mut t = tags_of(db, twin.id)?;
            // 一份是以前讀的、一份是現在讀的才可能不一樣；CBR 的 MP3 大小常常剛好相同，不能全部打開
            let other = || (x.id <= since) != (twin.id <= since) || [&own, &t].iter().any(|t| doubts(&twin.path, t).contains(&true));
            if me.is_some() && traces(&twin.path, x.size, &t)[0] != me && other() {
                t = before(&own, &t, &twin.path, &mut again).unwrap_or(t);
            }
            if me.is_some() && traces(&twin.path, x.size, &t)[0] == me {
                // 歌名不同的是長度剛好一樣的另一首：這首只是暫時不在的話，紀錄會跑過去、回來也不會還。沒讀到文字的，檔名與時間也要相同
                if if tags::bare(&own) { base(&x.path) == base(&twin.path) && (x.mtime - mtime).abs() < NEAR } else { t.get("title") == own.get("title") } {
                    twin.near = tail(&x.path, &twin.path);
                    twins.push((twin.near, (twin.id, twin.path.clone())));
                    sure.push(twin);
                }
            }
        }
        let Some(near) = twins.iter().map(|t| t.0).max() else { continue };
        let own = touched(db, x.id, &x.path)? || own_album(db, x.id, matched.get_or_insert_with(|| picked(db, "'album'")).as_ref(), true)?;
        all.push(((own, near), x, twins, sure));
    }
    // 只剩一份能接時，沒有紀錄的不必接：有紀錄的先，再來是越像的。不見的檔案每次來的順序不同，固定下來結果才會一樣
    all.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
    let (mut heirs, mut rest) = (Heirs::default(), Vec::new());
    for (_, x, twins, sure) in all {
        match best(twins.into_iter().filter(|t| !heirs.used.contains_key(&t.1.0))) {
            // 更像的那份已經有人接，而且兩份都確定是同一首：留到後面和同一張的其他歌一起看，不要跑到精選裡的那一首
            Some((id, path)) if !sure.iter().any(|t| t.near > tail(&x.path, &path) && heirs.used.contains_key(&t.id)) => {
                heirs.to.push((x.id, id));
                heirs.take(db, x, id, path)?;
            }
            _ => rest.push((x, sure)),
        }
    }
    // 照上面選不出來的：有好幾份一樣像，或每一份都有人接了。都是同一首，給哪一份都對，不能丟掉
    let dir = |p: &str| index::home(p).to_string();
    let mut to: HashMap<String, String> = heirs.list.iter().map(|x| (dir(&x.0), dir(&x.1))).collect();
    // 同一張專輯還在的歌：這次已經認出來搬走的，或本來就沒有動的
    let near = |id: i64| -> Result<Option<String>> {
        let all: Vec<(i64, String)> = db.prepare_cached("SELECT f.id,f.path FROM tracks t JOIN files f ON f.id=t.id WHERE t.album_id=(SELECT album_id FROM tracks WHERE id=?)").map_err(err)?
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
        Ok(all.into_iter().find(|x| !ids.contains(&x.0)).map(|x| dir(&x.1)))
    };
    // 原本的資料夾裡不見的歌，在另一個資料夾裡有幾首
    let mut cover: HashMap<(String, String), usize> = HashMap::new();
    for (x, sure) in &rest {
        for d in sure.iter().map(|t| dir(&t.path)).collect::<HashSet<_>>() {
            *cover.entry((dir(&x.path), d)).or_default() += 1;
        }
    }
    // 只併紀錄的：原本的路徑、併到哪裡
    let mut more: Vec<(String, String)> = Vec::new();
    for (x, mut sure) in rest {
        if sure.is_empty() {
            continue;
        }
        // 同一張專輯的歌要接到同一個資料夾，專輯的更正才跟得上
        let home = match to.get(&dir(&x.path)) { Some(d) => Some(d.clone()), None => near(x.id)? };
        let there = |t: &Twin| home.as_ref().is_none_or(|d| *d == dir(&t.path));
        // 越像的、其他歌去的資料夾、整張越完整的、這次才出現的優先；再來是越晚加入的：先複製、後刪除時，晚加入的才是搬過去的那份
        let rank = |t: &Twin| (t.near, there(t), cover[&(dir(&x.path), dir(&t.path))], t.new);
        sure.sort_by(|a, b| rank(b).cmp(&rank(a)).then_with(|| if a.new { a.id.cmp(&b.id) } else { b.added.total_cmp(&a.added).then(b.id.cmp(&a.id)) }));
        // 還沒有人接、這次才出現或後來加入而且沒用過的，連編號一起接。
        // 最好的那份已經有人接時，不改接比較不完整的（精選裡的那一首），不然整張會拆開
        let whole = |t: &Twin| cover[&(dir(&x.path), dir(&t.path))];
        let (most, mut open) = (whole(&sure[0]), None);
        for t in sure.iter().filter(|t| there(t) && whole(t) >= most && !heirs.used.contains_key(&t.id)) {
            if t.new || t.id > x.id && !touched(db, t.id, &t.path)? {
                open = Some(t.clone());
                break;
            }
        }
        if let Some(t) = open {
            to.insert(dir(&x.path), dir(&t.path));
            heirs.to.push((x.id, t.id));
            heirs.take(db, x, t.id, t.path)?;
            continue;
        }
        let Twin { id, path, .. } = sure.swap_remove(0);
        to.entry(dir(&x.path)).or_insert_with(|| dir(&path));
        heirs.to.push((x.id, id));
        // 其他的只併紀錄。專輯的更正與配對跟著編號走：先接的那份沒有、這份有，就換這份接
        let mut from = x;
        if let Some((at, first)) = heirs.used.get(&id).copied().filter(|u| id > x.id && heirs.ids.contains_key(&u.1.id)) {
            let matched = matched.get_or_insert_with(|| picked(db, "'album'")).as_ref();
            if own_album(db, x.id, matched, true)? && !own_album(db, first.id, matched, true)? {
                heirs.list[at].0 = x.path.clone();
                heirs.ids.remove(&first.id);
                heirs.ids.insert(x.id, id);
                heirs.used.insert(id, (at, x));
                heirs.to.push((first.id, id));
                from = first;
            }
        }
        more.push((from.path.clone(), path));
    }
    // 編號沒有接過去的：專輯有更正或配對、留下的那張沒有時也要跟過去。原本那張一首都不剩才算，由 `index::rekey` 當成整張搬家；
    // 這次剛好有那張的歌回來時，照平常的規則跟著回來的
    let came: HashSet<String> = db.prepare("SELECT DISTINCT key FROM lb_back WHERE key IS NOT NULL").map_err(err)?.query_map([], |r| r.get(0)).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    let kept: HashMap<i64, i64> = heirs.ids.iter().map(|(x, id)| (*id, *x)).collect();
    let mut left: HashMap<i64, bool> = HashMap::new();
    for (x, id) in heirs.to.iter().filter(|t| !heirs.ids.contains_key(&t.0)) {
        let matched = matched.get_or_insert_with(|| picked(db, "'album'")).as_ref();
        let first = kept.get(id);
        // 留下的那張只設過版本的，不算有自己的：帶過去時版本留它的
        if !own_album(db, *x, matched, true)? || own_album(db, *id, matched, false)? || first.map_or(Ok(false), |f| own_album(db, *f, matched, false))? {
            continue;
        }
        let of = |id: i64| db.prepare_cached("SELECT a.id,a.key FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=?").map_err(err)?.query_row([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).optional().map_err(err);
        let Some((album, key)) = of(*x)?.filter(|a| !came.contains(&a.1)) else { continue };
        // 那張還有歌留著（分好幾次刪），或有幾首連編號接過去了：和分批搬家一樣，先記下已經過去幾首
        let left = match left.entry(album) {
            Entry::Occupied(e) => *e.get(),
            Entry::Vacant(e) => *e.insert(lib::ids(db, "SELECT t.id FROM tracks t JOIN files f ON f.id=t.id WHERE t.album_id=?", vec![album.into()])?.iter().any(|t| !ids.contains(t) || heirs.ids.contains_key(t))),
        };
        match of(*id)?.filter(|_| left) {
            Some((_, to)) => db.prepare_cached("INSERT INTO lb_moved VALUES(?,?,1) ON CONFLICT(old,new) DO UPDATE SET n=n+1").map_err(err)?.execute([key, to]).map_err(err)?,
            None => {
                let id = first.unwrap_or(id);
                db.prepare_cached("INSERT OR IGNORE INTO lb_back VALUES(?,?)").map_err(err)?.execute(params![id, key]).map_err(err)?;
                db.prepare_cached("INSERT OR IGNORE INTO lb_todo VALUES('file',?)").map_err(err)?.execute([id]).map_err(err)?
            }
        };
    }
    // 兩份的寫法不同時（見 `before`），用名稱記的資料換成留下那份的寫法
    let (mut turned, mut twins) = (Vec::new(), Vec::new());
    for (x, id) in &heirs.to {
        let row = |id: &i64| db.prepare_cached("SELECT path,COALESCE(tags,'') FROM files WHERE id=?").map_err(err)?.query_row([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(err);
        let ((from, old), (to, new)) = (row(x)?, row(id)?);
        if old != new && body(&load_tags(&old)) != body(&load_tags(&new)) {
            turned.push(Turn { id: *x, from, old, to, new });
            twins.push(*id);
        }
    }
    let was = songs(db, &turned, false)?;
    // 佇列記的是編號：只併紀錄的也換成留下的那份，不然會從佇列裡消失
    let gone_to: Vec<(i64, i64)> = heirs.to.iter().filter(|t| !heirs.ids.contains_key(&t.0)).map(|(x, id)| (*x, *kept.get(id).unwrap_or(id))).collect();
    let Heirs { list, ids: heirs, .. } = heirs;
    follow(db, &list, true).map_err(err)?;
    // 一次只能有一份併進同一個檔案
    while !more.is_empty() {
        let mut seen = HashSet::new();
        let (now, rest): (Vec<_>, Vec<_>) = more.into_iter().partition(|x| seen.insert(x.1.clone()));
        follow(db, &now, true).map_err(err)?;
        more = rest;
    }
    for x in gone {
        if let Some(heir) = heirs.get(&x.id) {
            let added: Option<f64> = db.prepare_cached("DELETE FROM files WHERE id=? RETURNING added").map_err(err)?.query_row([x.id], |r| r.get(0)).map_err(err)?;
            db.prepare_cached("UPDATE files SET id=?,added=COALESCE(?,added) WHERE id=?").map_err(err)?.execute(params![x.id, added, heir]).map_err(err)?;
            db.prepare_cached("UPDATE tracks SET path=(SELECT path FROM files WHERE id=?1) WHERE id=?1").map_err(err)?.execute([x.id]).map_err(err)?;
            continue;
        }
        db.prepare_cached("INSERT OR REPLACE INTO lb_gone SELECT id,path,mtime,size,tags,added,(SELECT a.key FROM tracks t JOIN albums a ON a.id=t.album_id WHERE t.id=files.id),?2 FROM files WHERE id=?1").map_err(err)?.execute(params![x.id, now]).map_err(err)?;
        db.prepare_cached("DELETE FROM files WHERE id=?").map_err(err)?.execute([x.id]).map_err(err)?;
    }
    if !turned.is_empty() {
        // 新的名字底下只有接手的這幾首：不算本來就有別的歌（見 `rename`）。曲數重新整理時會再算
        db.execute("UPDATE people SET n=0 WHERE id IN (SELECT person_id FROM credits WHERE track_id IN (SELECT value FROM json_each(?1)) UNION SELECT char_id FROM credits WHERE track_id IN (SELECT value FROM json_each(?1)))
            AND NOT EXISTS(SELECT 1 FROM credits c WHERE (c.person_id=people.id OR c.char_id=people.id) AND c.track_id NOT IN (SELECT value FROM json_each(?1)))", [json!(twins).to_string()]).map_err(err)?;
        respell(db, &turned, was, picked(db, PICKED).as_ref())?;
    }
    db.execute("DELETE FROM lb_gone WHERE at<?", [now - 365.0 * DAY]).map_err(err)?;
    Ok(heirs.into_iter().map(|(to, from)| (from, to)).chain(gone_to).collect())
}

// ---------- 封面 ----------

struct Job {
    id: i64,
    places: Places,
    /// 找到時記的：前幾首的路徑與時間
    sig: String,
    /// 上次沒有找到時記的。看得到的圖和那時一樣就不必再找
    was: Option<String>,
}

impl Job {
    /// 看過哪些圖。資料夾讀不到時是 None。
    fn seen(&self, line: &Line) -> Option<String> {
        let first = self.places.folders.first()?.to_str()?;
        if line.off(first) {
            return None;
        }
        let t = self.places.trace();
        if t.is_none() {
            line.failed(first);
        }
        t.map(|t| format!("{}|{t}", self.sig))
    }
}

/// 找一張封面的結果。`none` 是沒找到時要記的：再加上找之前看得到的圖；資料夾讀不到就不記。
type Hunt = std::result::Result<(Hunted, Option<String>), String>;

/// 更正之後重新整理：專輯的索引、版本與封面。
pub fn redo(db_path: &Path, cache: &Path, roots: &[String], albums: &HashSet<i64>, o: &Options) -> Result<()> {
    let mut db = open(db_path)?;
    let mut done = None;
    if !index::built(&db) || albums.len() > 500 {
        index::rebuild(&mut db, roots)?;
    } else {
        done = Some(index::update(&mut db, roots, &HashSet::new(), albums)?);
    }
    covers(&mut db, cache, &Line::new(&roots.iter().map(|r| normpath(r)).collect::<Vec<_>>(), &[]), o, done.as_ref()).map(drop)
}

fn covers(db: &mut Connection, cache: &Path, line: &Line, o: &Options, only: Option<&HashSet<i64>>) -> Result<usize> {
    // 自己換的封面優先；拿掉時 `cover_sig` 已經清空，會從檔案重新取
    db.execute("UPDATE albums SET cover=(SELECT json_extract(value,'$') FROM lb_edit WHERE kind='album' AND field='cover' AND key=albums.key),cover_sig='edit'
        WHERE key IN (SELECT key FROM lb_edit WHERE kind='album' AND field='cover') AND n>0", []).map_err(err)?;
    // 更正已經跟著歌併到別張專輯
    db.execute("UPDATE albums SET cover=NULL,cover_sig=NULL WHERE cover_sig='edit' AND n>0 AND key NOT IN (SELECT key FROM lb_edit WHERE kind='album' AND field='cover')", []).map_err(err)?;
    let mut jobs = cover_jobs(db, only).map_err(err)?;
    let far = |jobs: &[Job]| o.threads_for(line, jobs.iter().flat_map(|j| &j.places.folders).filter_map(|p| p.to_str()));
    // 沒有封面的，看得到的圖和上次一樣就不必再找；磁碟不在的，等它回來再說
    let mut new = Vec::new();
    ordered(&jobs, far(&jobs), o.stop, |j| j.was.as_ref().is_none_or(|w| j.seen(line).is_some_and(|n| n != *w)), |_, n| { new.push(n); Ok(()) })?;
    let mut new = new.into_iter();
    jobs.retain(|_| new.next() == Some(true));
    let total = jobs.len();
    (o.progress)("covers", 0, total);
    let (mut batch, mut lost) = (Vec::new(), false);
    let readers = far(&jobs);
    // 解碼與壓縮比讀檔久得多。留一個核心給畫面；大圖一張就要幾十 MB，不能開太多
    let hands = if o.workers.is_some() { readers } else { readers.max(std::thread::available_parallelism().map_or(1, |n| n.get() - 1).min(6)) };
    let disk = Disk::new(readers);
    let hunt = |j: &Job| -> Hunt {
        let at = j.places.first.first().and_then(|p| p.to_str()).unwrap_or_default();
        let none = disk.read(|| j.seen(line));
        if line.off(at) {
            return Err("磁碟或網路位置沒有回應".into());
        }
        Ok((j.places.find_by(cache, &disk).inspect_err(|_| { line.failed(at); })?, none))
    };
    ordered(&jobs, hands, o.stop, hunt, |i, r| {
        match r {
            Ok(found) => batch.push((i, found)),
            // 讀不到或存不進去的不記，下次掃描再做
            Err(e) if !lost => {
                lost = true;
                crate::log(&format!("有封面做不出來，下次掃描再試：{e}"));
            }
            Err(_) => {}
        }
        if (i + 1) % 25 == 0 || i + 1 == total {
            let tx = begin(db)?;
            for (i, (found, none)) in batch.drain(..) {
                let j: &Job = &jobs[i];
                let (hash, sig) = match found {
                    Hunted::Cover(h) => (Some(h), Some(j.sig.clone())),
                    // 讀不到檔案時不要記成「沒有封面」
                    _ if !j.places.first.iter().any(|t| t.exists()) => continue,
                    Hunted::Not(why) => (None, none.map(|s| format!("{s}|{why}"))),
                };
                tx.prepare_cached("UPDATE albums SET cover=?,cover_sig=? WHERE id=?").map_err(err)?.execute(params![hash, sig, j.id]).map_err(err)?;
            }
            tx.commit().map_err(err)?;
            (o.progress)("covers", i + 1, total);
        }
        Ok(())
    })?;
    Ok(total)
}

/// 這些資料夾有變動：附近沒有封面的專輯，看是不是多了圖。`None` 是全部。
fn bare(db: &Connection, dirs: Option<&HashSet<String>>) -> rusqlite::Result<HashSet<i64>> {
    let all: Vec<(i64, String)> = db.prepare_cached("SELECT id,folder FROM albums WHERE n>0 AND cover IS NULL")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    // 圖最深在「專輯\Disc 1\Scans」，最淺在「專輯\FLAC」的外面
    let near = |folder: &str, dir: &str| within(folder, dir) || Path::new(dir).ancestors().take(3).any(|a| a == Path::new(folder));
    Ok(all.into_iter().filter(|(_, f)| dirs.is_none_or(|l| l.iter().any(|d| near(f, d)))).map(|x| x.0).collect())
}

/// 整軌裡的歌是同一個檔案，讀一次就好。
fn files(list: Vec<(String, f64)>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = list.iter().map(|x| cue::real(&x.0).into()).collect();
    v.dedup();
    v
}

/// `cover_sig` 拆成看過哪些圖與沒有封面的原因；有封面的、舊版寫的沒有原因。
pub(crate) fn why(sig: &str) -> Option<(&str, &str)> {
    sig.rsplit_once('|').filter(|x| crate::cover::is_why(x.1))
}

/// 前三首的檔案沒變過的專輯不必重做封面；沒有封面的，看得到的圖不同時再找一次。
fn cover_jobs(db: &Connection, only: Option<&HashSet<i64>>) -> rusqlite::Result<Vec<Job>> {
    let mut paths: HashMap<i64, Vec<(String, f64)>> = HashMap::new();
    let mut dirs: HashMap<i64, Vec<PathBuf>> = HashMap::new();
    let cond = if let Some(ids) = only {
        index::put_ids(db, "i_album", ids.iter().copied())?;
        "WHERE t.album_id IN (SELECT id FROM i_album UNION SELECT id FROM albums WHERE n>0 AND cover_sig IS NULL)"
    } else {
        ""
    };
    let mut q = db.prepare(&format!("SELECT t.album_id,t.path,f.mtime,e.key IS NOT NULL FROM tracks t JOIN files f ON f.id=t.id LEFT JOIN lb_edit e ON e.kind='track' AND e.key=t.path AND e.field='into' {cond} ORDER BY t.disc,t.no"))?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let path: String = r.get(1)?;
        let list = paths.entry(r.get(0)?).or_default();
        // 合成一張的，每個資料夾的第一首也看
        let dir = if r.get(3)? { Path::new(&path).parent().map(Path::to_path_buf) } else { None };
        let new = dir.filter(|d| !dirs.get(&r.get_unwrap(0)).is_some_and(|l: &Vec<PathBuf>| l.contains(d)));
        if list.len() < 3 || new.is_some() {
            list.push((path, r.get(2)?));
        }
        if let Some(d) = new {
            dirs.entry(r.get(0)?).or_default().push(d);
        }
    }
    let mut out = Vec::new();
    let mut q = db.prepare("SELECT id,folder,cover_sig,cover IS NULL FROM albums WHERE n>0")?;
    let mut all = db.prepare("SELECT path FROM tracks WHERE album_id=? ORDER BY disc,no")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (id, folder, old, bare): (i64, String, Option<String>, bool) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
        let Some(list) = paths.remove(&id) else { continue };
        let sig = dumps(&Value::Array(list.iter().map(|(p, m)| json!([p, m])).collect()));
        let same = old.as_deref().is_some_and(|o| o == "edit" || o.starts_with(&sig));
        if same && !bare {
            continue;
        }
        let whole = all.query_map([id], |r| Ok((r.get(0)?, 0.0)))?.collect::<rusqlite::Result<_>>()?;
        let places = Places { first: files(list), folders: std::iter::once(folder.into()).chain(dirs.remove(&id).unwrap_or_default()).collect(), all: files(whole) };
        // 以前沒有記原因的一律再找
        let was = same.then(|| old.as_deref().and_then(self::why).map_or("", |o| o.0).to_string());
        out.push(Job { id, places, sig, was });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unclear_choices_are_not_made() {
        assert_eq!(best([(1, "a"), (2, "b"), (1, "c")].into_iter()), Some("b"));
        assert_eq!(best([(2, "a"), (2, "b"), (1, "c")].into_iter()), None);
        assert_eq!(best([(2, "a"), (2, "b"), (3, "c")].into_iter()), Some("c"));
    }

    /// 有版權鎖的放不出來，搬過之後最愛與次數還是要跟過去；看不懂聲音的沒有長度，照舊不認。
    #[test]
    fn locked_songs_can_be_followed() {
        let t = |v: Value| traces("/甲/a.wma", 9, v.as_object().unwrap()).map(|x| x.is_some());
        let base = json!({"ok": false, "err": "有版權保護，不能播放", "title": "曲", "artist": ["甲"], "album": "集", "dur": 200.0, "rate": 44100, "bits": 0});
        let with = |k: &str, v: Value| { let mut b = base.clone(); b[k] = v; b };
        assert_eq!((t(base.clone()), t(with("ok", json!(true))), t(with("dur", Value::Null)), t(with("dur", json!(0.0)))), ([true; 3], [true; 3], [false; 3], [false; 3]));
    }

    #[test]
    fn large_losses_are_suspicious() {
        for (gone, all, want) in [(1, 3, false), (3, 3, true), (12, 13, false), (99, 150, false), (100, 150, true), (2000, 50000, false), (20000, 50000, true)] {
            assert_eq!(too_many(gone, all), want, "{gone}/{all}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn follows_junctions_without_looping() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, other) = (tmp.path().join("音樂"), tmp.path().join("另一顆磁碟"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("a.flac"), "").unwrap();
        for (at, to) in [("連接", &other), ("繞圈", &root)] {
            let ok = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(root.join(at)).arg(to).status().unwrap().success();
            assert!(ok);
        }
        let mut found = Vec::new();
        let mut trip = Trip::default();
        walk(root.to_str().unwrap(), true, &mut trip, &GO, |_, audio, _| { found.extend(audio.into_iter().map(|f| f.path)); true });
        assert_eq!(trip.mounts, [root.join("連接").to_str().unwrap()]);
        assert_eq!(found, [root.join("連接").join("a.flac").to_str().unwrap()]);
    }

    /// 走到一半整個資料夾斷線：不再一層一層去問，記成一處。
    #[cfg(unix)]
    #[test]
    fn a_dropped_root_ends_the_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, away) = (tmp.path().join("網路"), tmp.path().join("斷了"));
        for i in 0..5 {
            fs::create_dir_all(root.join(format!("{i}"))).unwrap();
            fs::write(root.join(format!("{i}/a.flac")), "").unwrap();
        }
        let (mut trip, mut n) = (Trip::default(), 0);
        walk(root.to_str().unwrap(), true, &mut trip, &GO, |_, _, _| { n += 1; if n == 2 { fs::rename(&root, &away).unwrap(); } true });
        assert_eq!((n, trip.bad), (2, vec![root.to_str().unwrap().to_string()]));
        // 只有一個資料夾讀不到的，其他的照看
        fs::rename(&away, &root).unwrap();
        let (mut trip, mut n) = (Trip::default(), 0);
        walk(root.to_str().unwrap(), true, &mut trip, &GO, |_, _, _| { n += 1; if n == 2 { (0..5).for_each(|i| drop(fs::rename(root.join(format!("{i}")), root.join(format!("{i}x"))))); } true });
        assert_eq!((n, trip.bad.len()), (2, 3));
    }
}
