//! 背景工作出錯時，只有那一件失敗，其他的照常做，並留下出錯的位置。
//!
//! 兩種用法：`attempt` 做一件事；`keep` 照顧一個會重來的執行緒，越來越慢，十分鐘內出錯三次就停。
//! 存檔用的一律是 `attempt`，永遠不停。紀錄只有工作名稱與程式位置，不寫 panic 的內容：裡面可能有歌名或路徑。
use crate::db::lock;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::panic::{catch_unwind, set_hook, take_hook, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

/// 對使用者說的話；真正的原因在紀錄裡。
pub const BROKE: &str = "Rondo 出錯了，這件事沒有做完";
/// 這段時間內出錯這麼多次就不再自己重來。
const SPAN: Duration = Duration::from_secs(600);
const MOST: usize = 3;

thread_local! {
    static HELD: Cell<bool> = const { Cell::new(false) };
    static AT: RefCell<String> = const { RefCell::new(String::new()) };
}

struct Fault {
    times: u32,
    at: String,
    stopped: bool,
}

static FAULTS: Mutex<BTreeMap<&'static str, Fault>> = Mutex::new(BTreeMap::new());
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ARMED: AtomicUsize = AtomicUsize::new(0);
static TRIPS: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

/// 只留程式自己的檔名與行號；別人的元件只寫名稱。
fn place(file: &str, line: u32) -> String {
    let file = file.replace('\\', "/");
    match ["core/src/", "app/src/"].iter().find_map(|p| file.rfind(p)) {
        Some(i) if !file.contains("/registry/") => format!("{}:{line}", &file[i..]),
        _ => "外部元件".into(),
    }
}

/// 記下出錯的位置。沒有人接住的也寫進紀錄檔。
pub fn install() {
    static ONE: Once = Once::new();
    ONE.call_once(|| {
        let old = take_hook();
        set_hook(Box::new(move |info| {
            let at = info.location().map_or_else(|| "位置不明".into(), |l| place(l.file(), l.line()));
            if HELD.with(Cell::get) {
                AT.with(|a| *a.borrow_mut() = at);
            } else {
                crate::log(&format!("程式出錯：{at}"));
                old(info);
            }
        }));
    });
}

fn caught<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    install();
    let before = HELD.replace(true);
    let r = catch_unwind(AssertUnwindSafe(f));
    HELD.set(before);
    r.map_err(|_| AT.with(|a| std::mem::take(&mut *a.borrow_mut())))
}

/// 檔案本來就可能是壞的，出錯不算程式的問題，不記錄。
pub fn quiet<T>(f: impl FnOnce() -> T) -> Option<T> {
    caught(f).ok()
}

/// 做一件事；出錯時記下來並回傳 None。
pub fn attempt<T>(name: &'static str, f: impl FnOnce() -> T) -> Option<T> {
    match caught(|| { trip(name); f() }) {
        Ok(v) => Some(v),
        Err(at) => {
            note(name, &at);
            None
        }
    }
}

fn note(name: &'static str, at: &str) {
    crate::log(&format!("背景工作出錯：{name}：{at}"));
    let mut all = lock(&FAULTS);
    let f = all.entry(name).or_insert(Fault { times: 0, at: String::new(), stopped: false });
    (f.times, f.at) = (f.times + 1, at.into());
    COUNT.fetch_add(1, SeqCst);
}

/// 最近幾次出錯的時間；決定隔多久再試，或是不再試。
#[derive(Default)]
pub struct Pace(Vec<Instant>);

impl Pace {
    pub fn wait(&mut self) -> Option<Duration> {
        self.at(Instant::now())
    }

    fn at(&mut self, now: Instant) -> Option<Duration> {
        self.0.retain(|t| now.duration_since(*t) < SPAN);
        self.0.push(now);
        (self.0.len() < MOST).then(|| Duration::from_secs(5 * 3u64.pow(self.0.len() as u32 - 1)))
    }
}

/// 不再自己重來了，讓使用者看得到。
pub fn stopped(name: &'static str) {
    crate::log(&format!("背景工作一直出錯，先停下：{name}"));
    if let Some(f) = lock(&FAULTS).get_mut(name) {
        f.stopped = true;
    }
    COUNT.fetch_add(1, SeqCst);
}

/// 照顧一個執行緒：`f` 正常回來就結束，出錯就隔一下重來。
pub fn keep(name: &'static str, gone: impl Fn() -> bool, mut f: impl FnMut()) {
    let mut pace = Pace::default();
    while attempt(name, &mut f).is_none() {
        let Some(wait) = pace.wait() else { return stopped(name) };
        let end = Instant::now() + wait;
        while Instant::now() < end {
            if gone() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// 出錯的總次數，畫面用來知道有沒有新的。
pub fn count() -> usize {
    COUNT.load(SeqCst)
}

/// 有哪些工作停下來了。
pub fn halted() -> Vec<&'static str> {
    lock(&FAULTS).iter().filter(|f| f.1.stopped).map(|f| *f.0).collect()
}

/// 問題報告用的。
pub fn lines() -> Vec<String> {
    lock(&FAULTS).iter().map(|(k, f)| format!("{k}：{} 次，{}{}", f.times, f.at, if f.stopped { "，已停下" } else { "" })).collect()
}

/// 測試用：讓某一種工作接下來出錯幾次。
#[doc(hidden)]
pub fn arm(name: &str, times: u32) {
    lock(&TRIPS).get_or_insert_default().insert(name.into(), times);
    ARMED.fetch_add(1, SeqCst);
}

fn trip(name: &str) {
    if ARMED.load(SeqCst) == 0 {
        return;
    }
    let hit = lock(&TRIPS).as_mut().and_then(|t| t.get_mut(name)).is_some_and(|n| *n > 0 && { *n -= 1; true });
    assert!(!hit, "測試");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_failure_does_not_stop_the_rest() {
        assert_eq!(attempt("甲", || 1), Some(1));
        assert_eq!(attempt("甲", || -> i32 { panic!("秘密的歌名") }), None);
        assert_eq!(attempt("甲", || 2), Some(2));
        let l = lines().into_iter().find(|l| l.starts_with('甲')).unwrap();
        assert!(l.starts_with("甲：1 次，core/src/steady.rs:") && !l.contains("秘密"), "{l}");
    }

    #[test]
    fn slows_down_then_gives_up() {
        let (mut p, t) = (Pace::default(), Instant::now());
        let s = Duration::from_secs;
        assert_eq!([p.at(t), p.at(t + s(5)), p.at(t + s(20))], [Some(s(5)), Some(s(15)), None]);
        assert_eq!(p.at(t + s(900)), Some(s(5)), "隔久了重新算");
    }

    #[test]
    fn a_worker_comes_back() {
        let mut runs = 0;
        keep("測試一", || false, || {
            runs += 1;
            assert!(runs > 1, "第一次出錯");
        });
        assert_eq!(runs, 2);
    }

    #[test]
    fn hides_where_the_program_was_built() {
        assert_eq!(place(r"C:\build\core\src\db.rs", 4), "core/src/db.rs:4");
        assert_eq!(place("/root/.cargo/registry/src/x/rusqlite-1/core/src/a.rs", 4), "外部元件");
    }
}
