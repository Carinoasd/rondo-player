//! 監看音樂資料夾：只回報「這些路徑看一下」，改了什麼由音樂庫自己列出資料夾判斷。
//!
//! 分兩段：`Watcher` 向系統要通知（Windows 用 ReadDirectoryChangesW、macOS 用 FSEvents，沒有變動時不讀磁碟，硬碟可以休眠）；
//! `Pending` 等檔案真的寫完，並把短時間內的大量變動合成一批。
use crate::library::normpath;
use crate::tags;
use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap};
use std::fs;
use std::path::{Path, MAIN_SEPARATOR};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// 出現、改變、消失或改名（新舊名稱都有）的檔案與資料夾，絕對路徑。
    Paths(Vec<String>),
    /// 這個根目錄可能漏了變動，要整個檢查一次。
    Rescan(String),
    /// 根目錄現在讀不到（磁碟拔掉、資料夾改名）。這不是「檔案被刪」。
    Away(String),
    /// 根目錄又讀得到了；後面一定接著 `Rescan`。
    Back(String),
}

const RETRY: (Duration, Duration) = (Duration::from_secs(2), Duration::from_secs(30));
const CHECK: Duration = Duration::from_secs(30);
/// 一批超過這個數量時，逐一處理不如整個檢查一次，也免得佔記憶體。
const MANY: usize = 20_000;

/// 丟掉時停止所有執行緒並等它們結束（回呼還在執行時會等它做完，所以不能在回呼裡丟掉）。
pub struct Watcher {
    stop: Arc<os::Stop>,
    threads: Vec<JoinHandle<()>>,
}

impl Watcher {
    /// 回傳時監看已經生效，之後的變動都會通知；所以要「先監看、再掃描」，中間才沒有空隙。
    /// 硬碟或網路太慢時最多等 5 秒，晚生效的根目錄會補一個 `Rescan`。訊號裡的根目錄是 `normpath` 過的寫法。
    pub fn start(roots: Vec<String>, send: impl Fn(Signal) + Send + Sync + 'static) -> Self {
        Self::start_with(roots, CHECK, send)
    }

    /// 測試用：可以縮短「根目錄還是不是同一個」的檢查間隔。
    #[doc(hidden)]
    pub fn start_with(roots: Vec<String>, check: Duration, send: impl Fn(Signal) + Send + Sync + 'static) -> Self {
        let (stop, send) = (Arc::new(os::Stop::new()), Arc::new(send));
        let roots: BTreeSet<String> = roots.iter().map(|r| normpath(r)).collect();
        // 容量 0：等不及而放棄接收後，對方一定會知道自己晚了
        let (tx, rx) = sync_channel(0);
        let threads: Vec<_> = roots.into_iter().map(|root| {
            let (stop, send, tx) = (stop.clone(), send.clone(), tx.clone());
            std::thread::spawn(move || run(&root, &stop, check, &*send, tx))
        }).collect();
        let end = Instant::now() + Duration::from_secs(5);
        for _ in &threads {
            if rx.recv_timeout(end.saturating_duration_since(Instant::now())).is_err() {
                break;
            }
        }
        Self { stop, threads }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.set();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))] // 定時列出的不會漏
enum Step {
    Stop,
    Idle,
    Paths(Vec<String>),
    Rescan,
    Lost,
}

fn run(root: &str, stop: &os::Stop, check: Duration, send: &dyn Fn(Signal), ready: SyncSender<()>) {
    let (mut ready, mut away, mut wait) = (Some(ready), false, RETRY.0);
    loop {
        let eye = os::Eye::open(root);
        let late = ready.take().is_some_and(|r| r.send(()).is_err());
        if let Some(mut eye) = eye {
            if away {
                send(Signal::Back(root.into()));
            }
            if away || late {
                send(Signal::Rescan(root.into()));
            }
            away = false;
            let born = Instant::now();
            loop {
                match eye.step(stop, check) {
                    Step::Stop => return,
                    Step::Idle => {}
                    Step::Paths(p) if p.is_empty() => {}
                    Step::Paths(p) if p.len() <= MANY => send(Signal::Paths(p)),
                    Step::Paths(_) | Step::Rescan => send(Signal::Rescan(root.into())),
                    Step::Lost => break,
                }
            }
            // 接觸不良的磁碟會一直斷線又接回，每次都要整個檢查；撐過一分鐘才恢復成很快重試
            if born.elapsed() > Duration::from_secs(60) {
                wait = RETRY.0;
            }
        }
        if !away {
            away = true;
            send(Signal::Away(root.into()));
        }
        if stop.wait(wait) {
            return;
        }
        wait = (wait * 2).min(RETRY.1);
    }
}

#[cfg(windows)]
pub(crate) use os::folder_id;

/// 路徑現在指到的（`now`）還是不是一開始打開的那個資料夾（`first`）。`held` 再問一次一直開著的那個代號。
///
/// 編號由對方的裝置給，有的網路硬碟過一陣子就換一個，不能因此當成斷線、整個重新比對：
/// 開著的那個現在也是同一個新編號，就還是它；同一個代號連問兩次都不同的，編號沒有意義，打得開就算在。
#[cfg(any(windows, test))]
fn same_folder<T: PartialEq>(first: T, now: Option<T>, held: impl Fn() -> Option<T>) -> bool {
    let Some(now) = now else { return false };
    if now == first {
        return true;
    }
    held().is_some_and(|a| a == now || held().is_some_and(|b| a != b))
}

/// 音檔、圖片與 CUE。
fn media(path: &str) -> bool {
    tags::is_audio(path) || crate::cue::is_cue(path) || crate::cover::is_image(path)
}

/// 消失的路徑無法查是檔案還是資料夾；只有這些副檔名確定不是資料夾，其餘寧可多看一次。
#[cfg(any(windows, target_os = "macos", test))]
fn other(path: &str) -> bool {
    const OTHER: [&str; 17] = ["txt", "log", "lrc", "m3u", "m3u8", "nfo", "pdf", "ini", "db", "tmp", "part", "crdownload", "url", "lnk", "zip", "rar", "gif"];
    path.rsplit_once('.').is_some_and(|(_, x)| OTHER.iter().any(|o| x.eq_ignore_ascii_case(o)))
}

/// 把系統給的通知整理成要看的路徑。獨立成純函式，在別的系統上也能測。
#[cfg(any(windows, test))]
mod parse {
    use super::{media, other};
    use std::collections::BTreeMap;

    const REMOVED: u32 = 2;
    const MODIFIED: u32 = 3;
    const RENAMED_OLD: u32 = 4;

    /// 緩衝區裡的（動作、名稱）；長度或位移不合理時回傳 None。
    fn entries(buf: &[u8]) -> Option<Vec<(u32, Vec<u16>)>> {
        let (mut out, mut at) = (Vec::new(), 0usize);
        loop {
            let num = |i: usize| Some(u32::from_le_bytes(buf.get(at + i..at + i + 4)?.try_into().ok()?));
            let (next, action, len) = (num(0)? as usize, num(4)?, num(8)? as usize);
            let name = buf.get(at + 12..at.checked_add(12)?.checked_add(len)?)?;
            if len % 2 != 0 || (next != 0 && next < 12 + len) {
                return None;
            }
            out.push((action, name.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect()));
            if next == 0 {
                return Some(out);
            }
            at = at.checked_add(next)?;
        }
    }

    /// 8.3 短檔名（`MUSIC~1`、`ABCDEF~2.FLA`）。歌名常有 `~`，全都當成短檔名會變成一直檢查上層，所以要完全符合格式。
    fn short(name: &str) -> bool {
        let (base, ext) = name.split_once('.').unwrap_or((name, ""));
        let tail = base.rsplit_once('~').filter(|(head, n)| !head.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        tail.is_some() && base.chars().count() <= 8 && ext.chars().count() <= 3 && !name.contains(' ') && !ext.contains('.')
    }

    /// 要看的路徑；None 表示要整個檢查。`dir` 回答路徑是不是資料夾，查不到時是 None。
    pub fn paths(root: &str, buf: &[u8], dir: impl Fn(&str) -> Option<bool>) -> Option<Vec<String>> {
        // 同一個路徑在一批裡常出現好幾次，先合併再查。第 0 位元表示名稱不完整、改看上層
        let mut seen: BTreeMap<String, u32> = BTreeMap::new();
        let base = root.trim_end_matches('\\');
        for (action, name) in entries(buf)? {
            let (mut path, mut whole) = (base.to_string(), true);
            for part in name.split(|c| *c == b'\\' as u16) {
                let Some(part) = String::from_utf16(part).ok().filter(|p| !short(p)) else { whole = false; break };
                path.push('\\');
                path.push_str(&part);
            }
            if path.len() <= base.len() + 1 {
                return None;
            }
            *seen.entry(path).or_default() |= if whole { 1 << action.min(31) } else { 1 };
        }
        seen.retain(|p, bits| {
            if *bits & 1 != 0 {
                return true;
            }
            // 裡面的檔案一有變動，資料夾就跟著「改變」；檔案自己會有通知
            if *bits == 1 << MODIFIED {
                return media(p) && dir(p) != Some(true);
            }
            let other = other(p);
            media(p) || (*bits & (1 << REMOVED | 1 << RENAMED_OLD) != 0 && !other) || dir(p).unwrap_or(!other)
        });
        Some(seen.into_keys().collect())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn pack(list: &[(u32, &[u16])]) -> Vec<u8> {
            let mut out = Vec::new();
            for (i, (action, name)) in list.iter().enumerate() {
                let size = (12 + name.len() * 2).next_multiple_of(4);
                let next = if i + 1 == list.len() { 0 } else { size };
                let at = out.len();
                for n in [next as u32, *action, name.len() as u32 * 2] {
                    out.extend(n.to_le_bytes());
                }
                out.extend(name.iter().flat_map(|c| c.to_le_bytes()));
                out.resize(at + size, 0);
            }
            out
        }

        fn run(list: &[(u32, &str)]) -> Option<Vec<String>> {
            let wide: Vec<(u32, Vec<u16>)> = list.iter().map(|(a, n)| (*a, n.encode_utf16().collect())).collect();
            let refs: Vec<(u32, &[u16])> = wide.iter().map(|(a, n)| (*a, n.as_slice())).collect();
            // 測試裡最後一段有「夾」就是資料夾，有「無」就是查不到
            paths(r"D:\", &pack(&refs), |p| { let n = p.rsplit('\\').next()?; if n.contains('無') { None } else { Some(n.contains('夾')) } })
        }

        #[test]
        fn keeps_what_matters() {
            let got = run(&[(1, r"夾\一.flac"), (3, r"夾\一.flac"), (3, "夾"), (3, "夾.flac"), (1, r"夾\筆記.txt"), (1, "新夾.txt"), (2, "Vol.1"), (2, "x.TXT"), (4, "舊名"), (5, "新夾"), (3, "a.dat"), (1, "a.dat"), (1, "無.x")]).unwrap();
            let mut want: Vec<String> = [r"夾\一.flac", "新夾.txt", "Vol.1", "舊名", "新夾", "無.x"].iter().map(|x| format!(r"D:\{x}")).collect();
            want.sort();
            assert_eq!(got, want);
        }

        #[test]
        fn short_and_broken_names_go_up() {
            assert_eq!(run(&[(1, r"歌手\ALBUM~1\01.flac")]).unwrap(), [r"D:\歌手"]);
            assert_eq!(run(&[(1, r"歌手\ABCDEF~1.FLA")]).unwrap(), [r"D:\歌手"]);
            assert_eq!(run(&[(1, r"MUSIC~1\01.flac")]), None);
            assert_eq!(run(&[(1, r"夏 ~1st~\01 OP~1.flac")]).unwrap(), [r"D:\夏 ~1st~\01 OP~1.flac"]);
            let bad: Vec<u16> = "歌手\\".encode_utf16().chain([0xD800, 0x41]).collect();
            assert_eq!(paths(r"\\nas\音樂\", &pack(&[(2, &bad)]), |_| None).unwrap(), [r"\\nas\音樂\歌手"]);
        }

        #[test]
        fn malformed_buffers_are_refused() {
            let name: Vec<u16> = "a.flac".encode_utf16().collect();
            let good = pack(&[(1, &name), (1, &name)]);
            assert!(paths("D:", &good, |_| None).is_some());
            for (at, v) in [(0, 2u32), (0, 4), (0, 23), (0, 4096), (0, u32::MAX), (8, 7), (8, 4096), (8, u32::MAX), (32, 4096)] {
                let mut b = good.clone();
                b[at..at + 4].copy_from_slice(&v.to_le_bytes());
                assert!(paths("D:", &b, |_| None).is_none(), "{at} {v}");
            }
            for n in 0..good.len() {
                let _ = paths("D:", &good[..n], |_| None);
            }
            assert!(paths("D:", &[], |_| None).is_none());
        }
    }
}

/// FSEvents 的通知整理成要看的路徑。同一個路徑的多個動作會被系統合併，看不出先後，所以以磁碟現在的樣子為準。
#[cfg(any(target_os = "macos", test))]
mod events {
    use super::{media, other, MANY};
    use std::collections::BTreeMap;
    use unicode_normalization::UnicodeNormalization;

    // FSEvents.h 的 kFSEventStreamEventFlag…
    const DROPPED: u32 = 0x1; // MustScanSubDirs；UserDropped 與 KernelDropped 會和它一起出現
    const HISTORY_DONE: u32 = 0x10;
    const ROOT_CHANGED: u32 = 0x20;
    /// 要整個檢查：漏了通知、編號用完重來、根目錄的上層變了、底下有磁碟掛上或拔掉。
    const WHOLE: u32 = DROPPED | 0x2 | 0x4 | 0x8 | ROOT_CHANGED | 0x40 | 0x80;
    /// ItemCreated、ItemRemoved、ItemRenamed、ItemCloned。
    const MOVED: u32 = 0x100 | 0x200 | 0x800 | 0x40_0000;
    /// 所有 Item… 的動作（0x10000 以上那幾個是種類）；一個都沒有表示「這個資料夾裡有東西變了」。
    const ITEM: u32 = 0xFF00 | 0x40_0000;

    /// 收到但還沒處理的通知；同一個路徑只留一份。
    #[derive(Default)]
    pub struct Heap {
        seen: BTreeMap<Vec<u8>, u32>,
        all: u32,
    }

    impl Heap {
        pub fn add(&mut self, path: &[u8], flags: u32) {
            if flags & HISTORY_DONE != 0 {
                return;
            }
            self.all |= flags;
            if !self.whole() {
                *self.seen.entry(path.into()).or_default() |= flags;
            }
            if self.seen.len() > MANY {
                self.all |= DROPPED;
            }
            if self.whole() {
                self.seen.clear();
            }
        }
        pub fn is_empty(&self) -> bool {
            self.seen.is_empty() && !self.whole()
        }
        pub fn moved(&self) -> bool {
            self.all & ROOT_CHANGED != 0
        }
        fn whole(&self) -> bool {
            self.all & WHOLE != 0
        }
    }

    /// `path` 在 `real` 底下的部分，`real` 自己是空字串。一層一層比，組字方式與大小寫不同也算同一層：
    /// 只收得到這個根目錄的通知，不會因此認錯。
    fn under<'a>(real: &str, path: &'a str) -> Option<&'a str> {
        let fold = |s: &str| s.nfd().flat_map(char::to_lowercase).collect::<String>();
        let mut rest = path.strip_prefix('/')?;
        for want in real.split('/').filter(|x| !x.is_empty()) {
            let (head, tail) = rest.split_once('/').unwrap_or((rest, ""));
            if head != want && fold(head) != fold(want) {
                return None;
            }
            rest = tail;
        }
        Some(rest.trim_end_matches('/'))
    }

    /// 要看的路徑，用使用者加入時的根目錄寫法 `root`；`real` 是它解開符號連結後的樣子。None 表示要整個檢查。
    /// `dir` 回答路徑是不是資料夾，查不到時是 None。
    pub fn paths(root: &str, real: &str, heap: &Heap, dir: impl Fn(&str) -> Option<bool>) -> Option<Vec<String>> {
        if heap.whole() {
            return None;
        }
        let base = root.trim_end_matches('/');
        // 第 0 位元表示名稱不完整、改看上層（DROPPED 不會走到這裡，不會混在一起）
        let mut seen: BTreeMap<String, u32> = BTreeMap::new();
        for (raw, flags) in &heap.seen {
            let (path, mut flags) = match std::str::from_utf8(raw) {
                Ok(p) => (p, *flags),
                Err(e) => (std::str::from_utf8(&raw[..e.valid_up_to()]).ok()?.rsplit_once('/')?.0, 1),
            };
            if flags & ITEM == 0 {
                flags = 1;
            }
            // 系統磁碟的資料區有兩種寫法
            let rest = under(real, path).or_else(|| under(real, path.strip_prefix("/System/Volumes/Data")?))?;
            let name = rest.rsplit('/').next().unwrap_or_default();
            match rest {
                "" if flags == 1 => return None,
                "" => {} // 根目錄自己；裡面的檔案有各自的通知，換掉或不見由 Eye 檢查
                _ if flags != 1 && (name.starts_with("._") || name == ".DS_Store") => {}
                _ => *seen.entry(format!("{base}/{rest}")).or_default() |= flags,
            }
        }
        seen.retain(|p, flags| *flags & 1 != 0 || media(p) || match dir(p) {
            // 只是改了日期或標籤的資料夾不必整個列出
            Some(true) => *flags & MOVED != 0,
            Some(false) => false,
            None => !other(p),
        });
        Some(seen.into_keys().collect())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const NEW: u32 = 0x100;
        const GONE: u32 = 0x200;
        const EDIT: u32 = 0x1000;
        const FILE: u32 = 0x1_0000;
        const DIR: u32 = 0x2_0000;

        fn heap(list: &[(&str, u32)]) -> Heap {
            let mut h = Heap::default();
            list.iter().for_each(|(p, f)| h.add(p.as_bytes(), *f));
            h
        }

        /// 最後一段有「夾」就是資料夾，有「無」就是查不到。
        fn run(root: &str, real: &str, list: &[(&str, u32)]) -> Option<Vec<String>> {
            paths(root, real, &heap(list), |p| { let n = p.rsplit('/').next()?; if n.contains('無') { None } else { Some(n.contains('夾')) } })
        }

        #[test]
        fn keeps_what_matters() {
            let got = run("/r", "/r", &[
                ("/r/夾/一.flac", NEW | FILE), ("/r/夾/一.flac", EDIT | FILE), ("/r/無.flac", GONE | FILE), ("/r/無.cue", 0x800 | FILE),
                ("/r/新夾", NEW | DIR), ("/r/複製夾.txt", 0x40_0000 | DIR), ("/r/標籤夾", 0x8000 | DIR), ("/r/日期夾", 0x400 | DIR),
                ("/r/筆記.txt", NEW | FILE), ("/r/a.dat", GONE | FILE), ("/r/無 Vol.1", GONE | DIR), ("/r/無.TXT", GONE | FILE),
                ("/r/夾/._一.flac", NEW | FILE), ("/r/夾/.DS_Store", EDIT | FILE), ("/r", NEW | DIR), ("/r/舊夾", DIR), ("/r/深夾/", 0),
            ]).unwrap();
            let mut want = ["夾/一.flac", "無.flac", "無.cue", "新夾", "複製夾.txt", "無 Vol.1", "舊夾", "深夾"].map(|x| format!("/r/{x}"));
            want.sort();
            assert_eq!(got, want);
        }

        #[test]
        fn root_is_written_as_the_user_did() {
            let one = |root, real, path| run(root, real, &[(path, NEW | FILE)]).map(|x| x.concat());
            let is = |s: &str| Some(s.to_string());
            assert_eq!(one("/var/音樂", "/private/var/音樂", "/private/var/音樂/a.flac"), is("/var/音樂/a.flac"));
            assert_eq!(one("/連結/", "/Volumes/X", "/Volumes/X/a/b.flac"), is("/連結/a/b.flac"));
            assert_eq!(one("/連結", "/", "/a.flac"), is("/連結/a.flac"));
            assert_eq!(one("/", "/", "/a.flac"), is("/a.flac"));
            assert_eq!(one("/Volumes/X", "/Volumes/X/", "/Volumes/X/a.flac"), is("/Volumes/X/a.flac"));
            assert_eq!(one("/Users/我", "/Users/我", "/System/Volumes/Data/Users/我/a.flac"), is("/Users/我/a.flac"));
            // 組字與大小寫：根目錄用使用者的寫法，底下照系統給的
            assert_eq!(one("/Caf\u{e9}", "/Caf\u{e9}", "/cafe\u{301}/e\u{301}.flac"), is("/Caf\u{e9}/e\u{301}.flac"));
            assert_eq!(one("/ガ", "/カ\u{3099}", "/ガ/a.flac"), is("/ガ/a.flac"));
            // 只有開頭相同、不在底下、不是完整路徑：不知道是什麼就整個檢查
            for p in ["/Volumes/X2/a.flac", "/Volumes/a.flac", "/Volumes", "/", "", "a.flac"] {
                assert_eq!(one("/Volumes/X", "/Volumes/X", p), None, "{p}");
            }
        }

        #[test]
        fn lost_events_and_odd_names_are_never_dropped() {
            let good = ("/r/a.flac", NEW | FILE);
            for f in [0x1, 0x3, 0x5, 0x2, 0x4, 0x8, 0x20, 0x40, 0x80] {
                assert_eq!(run("/r", "/r", &[good, ("/別處", f), good]), None, "{f:x}");
                assert!(!heap(&[("", f)]).is_empty());
            }
            assert!(heap(&[("/r", ROOT_CHANGED), good]).moved() && !heap(&[good]).moved());
            assert!(heap(&[("/r", HISTORY_DONE)]).is_empty() && Heap::default().is_empty());
            // 沒有寫是什麼動作：資料夾裡有東西變了
            assert_eq!(run("/r", "/r", &[good, ("/r/", 0)]), None);
            let bad = |p: &[u8]| { let mut h = Heap::default(); h.add(p, GONE | FILE); paths("/r", "/r", &h, |_| None) };
            assert_eq!(bad(b"/r/x/\xff\xfe/1.flac").unwrap(), ["/r/x"]);
            assert_eq!(bad(b"/r/x/._\xff.flac").unwrap(), ["/r/x"]);
            for p in [&b"/r/\xff.flac"[..], b"/\xff/r", b"\xff"] {
                assert_eq!(bad(p), None);
            }
        }

        #[test]
        fn too_many_becomes_a_rescan() {
            let mut h = Heap::default();
            for i in 0..MANY * 2 {
                h.add(format!("/r/{}.flac", i % MANY).as_bytes(), NEW);
            }
            assert_eq!(paths("/r", "/r", &h, |_| None).unwrap().len(), MANY);
            h.add(b"/r/x.flac", NEW);
            h.add(b"/r/y.flac", NEW);
            assert!(h.seen.is_empty() && !h.is_empty() && !h.moved());
            assert_eq!(paths("/r", "/r", &h, |_| None), None);
        }
    }
}

#[cfg(windows)]
mod os {
    use super::{parse, Step};
    use std::cell::UnsafeCell;
    use std::fs::{self, File, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{null, null_mut};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_INVALID_FUNCTION, ERROR_NOTIFY_ENUM_DIR, ERROR_NOT_SUPPORTED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::Storage::FileSystem::*;
    use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects};
    use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

    /// 手動重設的事件。
    fn event() -> OwnedHandle {
        // SAFETY: 參數都可以是空的；成功時代號只交給 OwnedHandle 一個擁有者
        unsafe {
            let h = CreateEventW(null(), 1, 0, null());
            assert!(!h.is_null(), "無法建立事件");
            OwnedHandle::from_raw_handle(h)
        }
    }

    /// 等其中一個事件；回傳第幾個，逾時是 None。
    fn wait(list: &[&OwnedHandle], time: Duration) -> Option<usize> {
        let raw: Vec<_> = list.iter().map(|h| h.as_raw_handle()).collect();
        // SAFETY: 代號在等待期間都借用著，不會被關閉
        let r = unsafe { WaitForMultipleObjects(raw.len() as u32, raw.as_ptr(), 0, time.as_millis().min(1 << 30) as u32) };
        // 等待本身失敗時當作要停止，免得空轉
        if r == WAIT_TIMEOUT { None } else { Some((r - WAIT_OBJECT_0) as usize).filter(|i| *i < raw.len()).or(Some(0)) }
    }

    pub struct Stop(OwnedHandle);

    impl Stop {
        pub fn new() -> Self {
            Self(event())
        }
        pub fn set(&self) {
            // SAFETY: 事件由自己擁有
            unsafe { SetEvent(self.0.as_raw_handle()) };
        }
        pub fn wait(&self, time: Duration) -> bool {
            wait(&[&self.0], time).is_some()
        }
    }

    const SIZE: usize = 64 * 1024; // 網路磁碟不接受更大的緩衝區

    pub struct Eye {
        root: String,
        dir: File,
        id: (u32, u64),
        done: OwnedHandle,
        over: Box<UnsafeCell<OVERLAPPED>>,
        bufs: [Vec<u32>; 2], // 要對齊 4 個位元組。一塊給系統寫、一塊給自己讀，讀的時候也不漏接
        cur: usize,
        armed: bool,
    }

    /// 磁碟序號與檔案編號：同一個路徑可能已經換成別的資料夾。
    fn id(f: &File) -> Option<(u32, u64)> {
        // SAFETY: 結構全為 0 是合法的值，代號有效
        unsafe {
            let mut i: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            (GetFileInformationByHandle(f.as_raw_handle(), &mut i) != 0).then_some((i.dwVolumeSerialNumber, (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64))
        }
    }

    /// 長路徑與網路路徑由標準函式庫轉換；預設的共用方式允許別人改名與刪除。
    fn open(root: &str, access: u32) -> Option<File> {
        OpenOptions::new().access_mode(access).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED).open(root).ok()
    }

    pub(crate) fn folder_id(p: &std::path::Path) -> Option<(u32, u64)> {
        open(p.to_str()?, FILE_READ_ATTRIBUTES).and_then(|f| id(&f))
    }

    impl Eye {
        pub fn open(root: &str) -> Option<Self> {
            let dir = open(root, FILE_LIST_DIRECTORY)?;
            let mut eye = Self {
                root: root.into(), id: id(&dir)?, dir, done: event(), bufs: [vec![0; SIZE / 4], vec![0; SIZE / 4]], cur: 0, armed: false,
                // SAFETY: OVERLAPPED 全為 0 是規定的初始值
                over: Box::new(UnsafeCell::new(unsafe { std::mem::zeroed() })),
            };
            match eye.arm() {
                Ok(()) => Some(eye),
                // 有些網路磁碟不支援監看；資料夾仍讀得到，不能說它不見了
                Err(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => {
                    crate::log("這個音樂資料夾的磁碟不支援自動更新");
                    Some(eye)
                }
                Err(_) => None,
            }
        }

        fn arm(&mut self) -> Result<(), u32> {
            const WHAT: u32 = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
            // SAFETY: 呼叫時沒有進行中的要求（armed 為 false）；緩衝區與 OVERLAPPED 都在堆積上、位置不變，drop 會等要求結束才釋放
            let ok = unsafe {
                let over = self.over.get();
                ResetEvent(self.done.as_raw_handle()); // 上次的完成訊號留著，會把這次誤認為已經完成
                *over = std::mem::zeroed();
                (*over).hEvent = self.done.as_raw_handle();
                ReadDirectoryChangesW(self.dir.as_raw_handle(), self.bufs[self.cur].as_mut_ptr().cast(), SIZE as u32, 1, WHAT, null_mut(), over, None) != 0
            };
            self.armed = ok;
            // SAFETY: 只讀取剛才的錯誤碼
            if ok { Ok(()) } else { Err(unsafe { GetLastError() }) }
        }

        /// 收下完成的要求，得到寫入的位元組數。
        fn take(&mut self) -> Result<usize, u32> {
            let mut n = 0;
            // SAFETY: 要求送出過，OVERLAPPED 還在；回傳後系統不再使用緩衝區
            let ok = unsafe { GetOverlappedResult(self.dir.as_raw_handle(), self.over.get(), &mut n, 1) != 0 };
            self.armed = false;
            // SAFETY: 只讀取剛才的錯誤碼
            if ok { Ok((n as usize).min(SIZE)) } else { Err(unsafe { GetLastError() }) }
        }

        /// 代號會跟著改名的資料夾走，所以要看原本的路徑現在是不是同一個。只問屬性，不列出內容。
        fn same(&self) -> bool {
            super::same_folder(self.id, open(&self.root, FILE_READ_ATTRIBUTES).and_then(|f| id(&f)), || id(&self.dir))
        }

        pub fn step(&mut self, stop: &Stop, check: Duration) -> Step {
            let list = [&stop.0, &self.done];
            match wait(if self.armed { &list } else { &list[..1] }, check) {
                Some(0) => return Step::Stop,
                None => return if self.same() { Step::Idle } else { Step::Lost },
                Some(_) => {}
            }
            let (got, full) = (self.take(), self.cur);
            if !matches!(got, Ok(_) | Err(ERROR_NOTIFY_ENUM_DIR)) {
                return Step::Lost;
            }
            self.cur ^= 1;
            // 先看是不是同一個：根目錄剛被移走時，照舊路徑去看會以為檔案全都不見了
            if self.arm().is_err() || !self.same() {
                return Step::Lost;
            }
            let Ok(n @ 1..) = got else { return Step::Rescan };
            let bytes: Vec<u8> = self.bufs[full][..n.div_ceil(4)].iter().flat_map(|x| x.to_le_bytes()).take(n).collect();
            parse::paths(&self.root, &bytes, |p| fs::metadata(p).ok().map(|m| m.is_dir())).map_or(Step::Rescan, Step::Paths)
        }
    }

    impl Drop for Eye {
        fn drop(&mut self) {
            if self.armed {
                // SAFETY: 取消自己送出的要求；take 會等到系統不再寫入緩衝區
                unsafe { CancelIoEx(self.dir.as_raw_handle(), self.over.get()) };
                let _ = self.take();
            }
        }
    }
}

/// 函式與常數照 FSEvents.h、CoreFoundation 與 dispatch 的標頭檔。
#[cfg(target_os = "macos")]
mod os {
    use super::events::{self, Heap};
    use super::Step;
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::fs::{self, File};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Condvar, Mutex, Weak};
    use std::time::Duration;

    type Callback = extern "C" fn(*const c_void, *mut c_void, usize, *mut c_void, *const u32, *const u64);

    /// FSEventStreamContext；三個回呼都不用。
    #[repr(C)]
    struct Context {
        version: isize,
        info: *mut c_void,
        retain: *const c_void,
        release: *const c_void,
        describe: *const c_void,
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn FSEventStreamCreate(alloc: *const c_void, call: Callback, context: *const Context, paths: *const c_void, since: u64, latency: f64, flags: u32) -> *mut c_void;
        fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut c_void);
        fn FSEventStreamStart(stream: *mut c_void) -> u8;
        fn FSEventStreamStop(stream: *mut c_void);
        fn FSEventStreamInvalidate(stream: *mut c_void);
        fn FSEventStreamRelease(stream: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeArrayCallBacks: [usize; 5];
        fn CFStringCreateWithFileSystemRepresentation(alloc: *const c_void, path: *const c_char) -> *const c_void;
        fn CFArrayCreate(alloc: *const c_void, values: *const *const c_void, count: isize, calls: *const [usize; 5]) -> *const c_void;
        fn CFRelease(x: *const c_void);
    }

    // libSystem，標準函式庫已經連結
    unsafe extern "C" {
        fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
        fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
        fn dispatch_release(x: *mut c_void);
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }

    const SINCE_NOW: u64 = u64::MAX;
    /// NoDefer（安靜一陣子後的第一個通知馬上給，之後才每隔 LATENCY 給一批）、WatchRoot、FileEvents。
    const FLAGS: u32 = 0x2 | 0x4 | 0x10;
    const LATENCY: f64 = 0.5;

    /// 回呼與 `step` 之間的信箱；要停止時也從這裡叫醒。
    #[derive(Default)]
    struct Inbox(Mutex<(Heap, bool)>, Condvar);

    impl Inbox {
        fn stop(&self) {
            self.0.lock().unwrap().1 = true;
            self.1.notify_all();
        }
    }

    /// 停了沒有，以及要叫醒的信箱。
    #[derive(Default)]
    pub struct Stop(Mutex<(bool, Vec<Weak<Inbox>>)>, Condvar);

    impl Stop {
        pub fn new() -> Self {
            Self::default()
        }
        pub fn set(&self) {
            let mut s = self.0.lock().unwrap();
            s.0 = true;
            self.1.notify_all();
            s.1.iter().filter_map(Weak::upgrade).for_each(|b| b.stop());
        }
        pub fn wait(&self, time: Duration) -> bool {
            self.1.wait_timeout_while(self.0.lock().unwrap(), time, |s| !s.0).unwrap().0.0
        }
        fn join(&self, inbox: &Arc<Inbox>) {
            let mut s = self.0.lock().unwrap();
            s.1.retain(|b| b.strong_count() > 0);
            s.1.push(Arc::downgrade(inbox));
            if s.0 {
                inbox.stop();
            }
        }
    }

    extern "C" fn arrived(_: *const c_void, info: *mut c_void, count: usize, paths: *mut c_void, flags: *const u32, _: *const u64) {
        // SAFETY: info 是 Stream 擁有的 Inbox，Stream 的 drop 確定不會再有回呼後才放掉；
        // 沒有要求 CF 型別時 paths 是 count 個 C 字串，flags 也有 count 個，回呼期間都有效
        let (inbox, paths, flags) = unsafe {
            if count == 0 {
                return;
            }
            (&*info.cast::<Inbox>(), std::slice::from_raw_parts(paths.cast::<*const c_char>(), count), std::slice::from_raw_parts(flags, count))
        };
        let mut b = inbox.0.lock().unwrap();
        for (p, f) in paths.iter().zip(flags) {
            // SAFETY: 同上，每一個都是以 0 結尾的字串
            b.0.add(unsafe { CStr::from_ptr(*p) }.to_bytes(), *f);
        }
        drop(b);
        inbox.1.notify_all();
    }

    extern "C" fn nothing(_: *mut c_void) {}

    struct Stream {
        raw: *mut c_void,
        queue: *mut c_void,
        on: bool,
        _inbox: Arc<Inbox>, // 回呼拿著它的位址
    }

    impl Stream {
        /// 回傳 Some 時已經向系統登記好，之後的變動都會通知。
        fn start(real: &str, inbox: &Arc<Inbox>) -> Option<Self> {
            let path = CString::new(real).ok()?;
            let context = Context { version: 0, info: Arc::as_ptr(inbox).cast_mut().cast(), retain: null(), release: null(), describe: null() };
            // SAFETY: 字串、陣列與 context 在呼叫期間都有效；陣列自己保留字串，stream 自己保留陣列並複製 context，所以建立後就能放掉。
            // info 指向的 Inbox 由下面的 Stream 保留。queue 是空的（建立失敗）時不使用
            let mut s = unsafe {
                let text = CFStringCreateWithFileSystemRepresentation(null(), path.as_ptr());
                if text.is_null() {
                    return None;
                }
                let list = CFArrayCreate(null(), &text, 1, &raw const kCFTypeArrayCallBacks);
                CFRelease(text);
                if list.is_null() {
                    return None;
                }
                let raw = FSEventStreamCreate(null(), arrived, &context, list, SINCE_NOW, LATENCY, FLAGS);
                CFRelease(list);
                if raw.is_null() {
                    return None;
                }
                let queue = dispatch_queue_create(c"rondo.watch".as_ptr(), null());
                if queue.is_null() {
                    FSEventStreamRelease(raw);
                    return None;
                }
                Self { raw, queue, on: false, _inbox: inbox.clone() }
            };
            // SAFETY: 兩個都剛建立好、還沒釋放，而且先指定 queue 才能開始
            s.on = unsafe {
                FSEventStreamSetDispatchQueue(s.raw, s.queue);
                FSEventStreamStart(s.raw) != 0
            };
            s.on.then_some(s)
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: 順序照 FSEvents.h 的規定，每個只釋放一次。Invalidate 之後不會再排新的回呼；queue 一次只做一件事，
            // 等空工作做完，先前排進去的回呼也都結束了，這時才能放掉 Inbox（欄位在這個函式之後才丟掉）。
            // 這裡不在 queue 上，也沒有拿著 Inbox 的鎖，不會互等
            unsafe {
                if self.on {
                    FSEventStreamStop(self.raw);
                }
                FSEventStreamInvalidate(self.raw);
                dispatch_sync_f(self.queue, null_mut(), nothing);
                FSEventStreamRelease(self.raw);
                dispatch_release(self.queue);
            }
        }
    }

    /// 磁碟與檔案編號：同一個路徑可能已經換成別的資料夾。
    fn id(m: &fs::Metadata) -> Option<(u64, u64)> {
        m.is_dir().then(|| (m.dev(), m.ino()))
    }

    /// 系統對這個資料夾的寫法：符號連結解開，大小寫與組字照磁碟上的。
    fn real(f: &File) -> Option<String> {
        const F_GETPATH: i32 = 50;
        let mut buf = [0u8; 1024]; // MAXPATHLEN
        // SAFETY: 代號有效；F_GETPATH 最多寫入 MAXPATHLEN 個位元組
        let ok = unsafe { fcntl(f.as_raw_fd(), F_GETPATH, buf.as_mut_ptr()) != -1 };
        CStr::from_bytes_until_nul(&buf).ok()?.to_str().ok().filter(|p| ok && p.starts_with('/')).map(str::to_string)
    }

    pub struct Eye {
        root: String,
        real: String,
        id: (u64, u64),
        inbox: Arc<Inbox>,
        stream: Option<Stream>,
        joined: bool,
    }

    impl Eye {
        pub fn open(root: &str) -> Option<Self> {
            // 打開才知道有沒有權限讀；一直開著會讓磁碟退不出來，所以看完就關
            let f = File::open(root).ok()?;
            let (id, real) = (id(&f.metadata().ok()?)?, real(&f).unwrap_or_else(|| root.into()));
            drop(f);
            let inbox = Arc::<Inbox>::default();
            let eye = Self { stream: Stream::start(&real, &inbox), root: root.into(), real, id, inbox, joined: false };
            if eye.stream.is_none() {
                // 資料夾仍讀得到，不能說它不見了；之後再試
                crate::log("無法向系統登記監看音樂資料夾，稍後再試");
            }
            // 登記時剛好被換掉的話，監看的是舊的那個
            eye.same().then_some(eye)
        }

        /// 只問屬性，不列出內容。
        fn same(&self) -> bool {
            fs::metadata(&self.root).ok().and_then(|m| id(&m)) == Some(self.id)
        }

        pub fn step(&mut self, stop: &Stop, check: Duration) -> Step {
            if !std::mem::replace(&mut self.joined, true) {
                stop.join(&self.inbox);
            }
            let heap = {
                let mut b = self.inbox.1.wait_timeout_while(self.inbox.0.lock().unwrap(), check, |b| !b.1 && b.0.is_empty()).unwrap().0;
                if b.1 {
                    return Step::Stop;
                }
                std::mem::take(&mut b.0)
            };
            // 先看是不是同一個：根目錄剛被移走時，照舊路徑去看會以為檔案全都不見了
            if !self.same() {
                return Step::Lost;
            }
            if self.stream.is_none() {
                self.stream = Stream::start(&self.real, &self.inbox);
                return if self.stream.is_some() { Step::Rescan } else { Step::Idle };
            }
            // 移走又移回來，或上層改了名：位置可能不同，重新登記
            if heap.moved() {
                return Self::open(&self.root).map_or(Step::Lost, |new| { *self = new; Step::Rescan });
            }
            if heap.is_empty() {
                return Step::Idle;
            }
            events::paths(&self.root, &self.real, &heap, |p| fs::metadata(p).ok().map(|m| m.is_dir())).map_or(Step::Rescan, Step::Paths)
        }
    }
}

/// 其他系統只用來開發與測試：定時列出全部檔案比較。
#[cfg(not(any(windows, target_os = "macos")))]
mod os {
    use super::{media, Step};
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::{Condvar, Mutex};
    use std::time::{Duration, Instant, SystemTime};

    #[derive(Default)]
    pub struct Stop(Mutex<bool>, Condvar);

    impl Stop {
        pub fn new() -> Self {
            Self::default()
        }
        pub fn set(&self) {
            *self.0.lock().unwrap() = true;
            self.1.notify_all();
        }
        pub fn wait(&self, time: Duration) -> bool {
            *self.1.wait_timeout_while(self.0.lock().unwrap(), time, |s| !*s).unwrap().0
        }
    }

    type Shot = HashMap<String, Option<(SystemTime, u64)>>;

    pub struct Eye {
        root: String,
        old: Shot,
        took: Duration,
    }

    fn shot(root: &str) -> Option<Shot> {
        let (mut out, mut stack) = (Shot::new(), vec![PathBuf::from(root)]);
        while let Some(dir) = stack.pop() {
            for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let (Ok(m), Some(p)) = (e.metadata(), e.path().to_str().map(str::to_string)) else { continue };
                if m.is_dir() {
                    out.insert(p, None);
                    stack.push(e.path());
                } else if media(&p) {
                    out.insert(p, Some((m.modified().ok()?, m.len())));
                }
            }
        }
        // 走到一半根目錄不見了，結果不能信
        Path::new(root).is_dir().then_some(out)
    }

    impl Eye {
        pub fn open(root: &str) -> Option<Self> {
            let t = Instant::now();
            Some(Self { old: shot(root)?, root: root.into(), took: t.elapsed() })
        }

        pub fn step(&mut self, stop: &Stop, _: Duration) -> Step {
            if stop.wait((self.took * 20).max(Duration::from_secs(1))) {
                return Step::Stop;
            }
            let Some(new) = Self::open(&self.root) else { return Step::Lost };
            let old = std::mem::replace(self, new).old;
            let gone = old.keys().filter(|p| !self.old.contains_key(*p));
            Step::Paths(self.old.iter().filter(|(p, v)| old.get(*p) != Some(v)).map(|x| x.0).chain(gone).cloned().collect())
        }
    }
}

// ---------- 等檔案寫完 ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Look {
    Missing,
    Dir,
    /// `busy`：還有程式開著它寫入。
    File { size: i64, mtime: f64, busy: bool },
    /// 讀不到，例如磁碟不見了；不能當成檔案被刪。
    Unknown,
}

/// 安靜這麼久、前後看兩次都一樣才算寫完。
const QUIET: Duration = Duration::from_millis(1500);
/// 有檔案一直沒寫完時，已經好的最多再等這麼久。
const HOLD: Duration = Duration::from_secs(6);
const SLOW: Duration = Duration::from_secs(30);

struct Item {
    event: Instant,
    /// 下次要看的時間；None 表示已經寫完，在 `ready` 裡。
    at: Option<Instant>,
    /// 上次看到的樣子，以及從什麼時候起就是這樣。
    seen: Option<(Look, Instant)>,
    wait: Duration,
    settled: Option<Instant>,
    listed: bool,
}

/// 還沒確定寫完的路徑。`timer` 裡過期的項目不移除，取出時和 `Item::at` 不同就略過。
#[derive(Default)]
pub struct Pending {
    items: HashMap<Arc<str>, Item>,
    timer: BinaryHeap<Reverse<(Instant, Arc<str>)>>,
    ready: BTreeSet<(Instant, Arc<str>)>,
}

impl Pending {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 還在等的路徑。音樂庫列出新資料夾時，裡面還沒寫完的檔案要先跳過，之後會再交出來。
    pub fn contains(&self, path: &str) -> bool {
        self.items.contains_key(path)
    }

    /// 根目錄不見了：底下的都不必再看，回來時會整個檢查。
    pub fn forget(&mut self, root: &str) {
        let base = format!("{}{MAIN_SEPARATOR}", root.trim_end_matches(MAIN_SEPARATOR));
        let under = |p: &str| p == root || p.starts_with(&base);
        self.items.retain(|p, _| !under(p));
        self.ready.retain(|(_, p)| !under(p));
    }

    pub fn note(&mut self, paths: impl IntoIterator<Item = String>, now: Instant) {
        for p in paths {
            self.add(p.into(), now, now + QUIET);
        }
    }

    fn add(&mut self, path: Arc<str>, event: Instant, at: Instant) {
        let fresh = Item { event, at: None, seen: None, wait: QUIET, settled: None, listed: false };
        let old = self.items.insert(path.clone(), fresh);
        if let Some(t) = old.as_ref().and_then(|o| o.settled) {
            self.ready.remove(&(t, path.clone()));
        }
        // 已經排在更早的就沿用，時間到了再往後延；一直在寫的檔案才不會塞滿 timer
        let at = match old.and_then(|o| o.at) {
            Some(t) if t <= at => t,
            _ => {
                self.timer.push(Reverse((at, path.clone())));
                at
            }
        };
        self.items.get_mut(&path).expect("剛放進去").at = Some(at);
    }

    /// 多久以後要呼叫 `due`；沒有在等的東西時是 None。
    pub fn next(&self, now: Instant) -> Option<Duration> {
        if self.items.is_empty() {
            return None;
        }
        let look = self.timer.peek().map(|x| x.0 .0);
        let hold = self.ready.first().map(|x| x.0 + HOLD);
        let left = look.into_iter().chain(hold).min()?.saturating_duration_since(now);
        // 時間相近的一起看，不必每個檔案都醒來一次
        Some(if left.is_zero() { left } else { left.max(Duration::from_millis(100)) })
    }

    /// 可以一起處理的路徑（依路徑排序）。資料夾先看到時，裡面的音檔與圖片也各自等到寫完。
    pub fn due(&mut self, now: Instant, look: impl Fn(&str) -> Look + Sync) -> Vec<String> {
        self.due_with(now, |l| together(l, |p| look(p)), list)
    }

    /// `look` 一次看一整批；網路磁碟每看一個都要等，一個一個看時幾千首要好幾分鐘。`list` 列出資料夾底下的所有音檔與圖片。
    pub fn due_with(&mut self, now: Instant, mut look: impl FnMut(&[Arc<str>]) -> Vec<Look>, mut list: impl FnMut(&str) -> Vec<String>) -> Vec<String> {
        loop {
            let mut batch = Vec::new();
            while self.timer.peek().is_some_and(|x| x.0 .0 <= now) {
                let Some(Reverse((at, path))) = self.timer.pop() else { break };
                let Some(it) = self.items.get_mut(&path).filter(|i| i.at == Some(at)) else { continue };
                if it.event + QUIET > now {
                    it.at = Some(it.event + QUIET);
                    self.timer.push(Reverse((it.event + QUIET, path)));
                    continue;
                }
                // 同一個時間可能排了兩次；這一輪已經要看了
                it.at = None;
                batch.push(path);
            }
            if batch.is_empty() {
                break;
            }
            for (path, got) in batch.iter().zip(look(&batch)) {
                self.saw(path, got, now, &mut list);
            }
        }
        if self.ready.len() < self.items.len() && self.ready.first().is_none_or(|x| x.0 + HOLD > now) {
            return Vec::new();
        }
        let mut out: Vec<String> = std::mem::take(&mut self.ready).into_iter().map(|(_, p)| { self.items.remove(&p); p.to_string() }).collect();
        if self.items.is_empty() {
            self.timer.clear();
        }
        out.sort_unstable();
        out
    }

    fn saw(&mut self, path: &Arc<str>, got: Look, now: Instant, list: &mut impl FnMut(&str) -> Vec<String>) {
        let Some(it) = self.items.get_mut(path) else { return };
        let (seen, busy) = match got {
            Look::File { size, mtime, busy } => (Look::File { size, mtime, busy: false }, busy),
            l => (l, l == Look::Unknown),
        };
        let same = it.seen.filter(|(l, _)| *l == seen).map(|x| x.1);
        if same.is_some_and(|t| t + QUIET <= now) && !busy {
            it.settled = Some(now);
            self.ready.insert((now, path.clone()));
            return;
        }
        // 第一次看不算沒寫完；之後還在變或還開著，才越看越少
        if it.seen.is_some() && (same.is_none() || busy) {
            it.wait = (it.wait * 2).min(SLOW);
        }
        it.seen = Some((seen, same.unwrap_or(now)));
        it.at = Some(now + it.wait);
        self.timer.push(Reverse((now + it.wait, path.clone())));
        if seen == Look::Dir && !std::mem::replace(&mut it.listed, true) {
            for f in list(path) {
                let f: Arc<str> = f.into();
                // 和資料夾同一輪就先看一次，才不會多等一段時間
                if !self.items.contains_key(&f) {
                    self.add(f, now.checked_sub(QUIET).unwrap_or(now), now);
                }
            }
        }
    }
}

/// 每一個都要等磁碟回答的事，同時做幾個；順序和 `items` 相同。
pub(crate) fn together<T: Sync, U: Send>(items: &[T], work: impl Fn(&T) -> U + Sync) -> Vec<U> {
    let n = items.len().div_ceil(8).max(8);
    if items.len() <= n {
        return items.iter().map(work).collect();
    }
    let work = &work;
    std::thread::scope(|s| {
        let all: Vec<_> = items.chunks(n).map(|c| s.spawn(move || c.iter().map(work).collect::<Vec<U>>())).collect();
        all.into_iter().flat_map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    })
}

/// 路徑所在磁碟的最上層。macOS 的外接與網路磁碟在 `/Volumes/名稱`，拔掉時只有這一層不見。
fn top(path: &Path) -> Option<&Path> {
    let disk = path.ancestors().find(|p| cfg!(target_os = "macos") && p.parent() == Some(Path::new("/Volumes")));
    disk.or(path.ancestors().last())
}

pub fn look(path: &str) -> Look {
    let m = match fs::metadata(path) {
        Ok(m) => m,
        // 磁碟拔掉時也會說「找不到」；連最上層都沒有，就不是檔案被刪
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) =>
            return if top(Path::new(path)).is_some_and(Path::exists) { Look::Missing } else { Look::Unknown },
        Err(_) => return Look::Unknown,
    };
    if m.is_dir() {
        return Look::Dir;
    }
    let mtime = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64());
    Look::File { size: m.len() as i64, mtime, busy: busy(path) }
}

/// 檔案總管複製時一開始就佔好全部大小，只看大小不夠；不允許別人寫入地開開看，才知道有沒有人還在寫。
#[cfg(windows)]
fn busy(path: &str) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
    fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE).open(path)
        .is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32))
}

/// macOS 也查不出來；但寫入的檔案關閉時一定有通知，會重新看一次。
#[cfg(not(windows))]
fn busy(_: &str) -> bool {
    false
}

/// 資料夾底下所有的音檔與圖片，不跟符號連結。
fn list(dir: &str) -> Vec<String> {
    let (mut out, mut stack) = (Vec::new(), vec![Path::new(dir).to_path_buf()]);
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return out;
    }
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                stack.push(e.path());
            } else if let Some(p) = e.path().to_str().filter(|p| media(p)) {
                out.push(p.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// 網路硬碟給的編號不一定固定：換了編號還是同一個就不算斷線，真的換成別的才算。
    #[test]
    fn folder_numbers_that_wander() {
        let same = |now: Option<u32>, held: &[Option<u32>]| {
            let at = std::cell::Cell::new(0);
            same_folder(1, now, || { let i = at.get(); at.set(i + 1); held[i.min(held.len() - 1)] })
        };
        assert!(same(Some(1), &[None]), "沒變");
        assert!(same(Some(7), &[Some(7)]), "對方重新編過號，開著的也跟著變");
        assert!(same(Some(7), &[Some(8), Some(9)]), "每問一次都不同");
        assert!(!same(Some(7), &[Some(1)]), "資料夾被移走，換了一個新的");
        assert!(!same(Some(7), &[Some(5)]) && !same(Some(7), &[None]) && !same(None, &[Some(1)]), "換了磁碟、斷線");
    }

    /// 假的時間與磁碟：每 100 毫秒檢查一次，記下每一批交出的時間。
    struct Fake {
        t0: Instant,
        ms: u64,
        q: Pending,
        disk: HashMap<String, Look>,
        looks: usize,
        out: Vec<(u64, Vec<String>)>,
    }

    fn file(size: i64, busy: bool) -> Look {
        Look::File { size, mtime: 1.0, busy }
    }

    impl Fake {
        fn new() -> Self {
            Self { t0: Instant::now() + Duration::from_secs(100), ms: 0, q: Pending::new(), disk: HashMap::new(), looks: 0, out: Vec::new() }
        }
        fn now(&self) -> Instant {
            self.t0 + Duration::from_millis(self.ms)
        }
        fn put(&mut self, p: &str, l: Look) {
            self.disk.insert(p.into(), l);
            self.q.note([p.to_string()], self.now());
        }
        fn run(&mut self, ms: u64) {
            for _ in 0..ms / 100 {
                self.ms += 100;
                if self.q.next(self.now()) != Some(Duration::ZERO) {
                    continue;
                }
                let (disk, n) = (&self.disk, RefCell::new(0));
                let got = self.q.due_with(self.now(), |l| l.iter().map(|p| { *n.borrow_mut() += 1; disk.get(&**p).copied().unwrap_or(Look::Missing) }).collect(),
                    |d| disk.keys().filter(|p| p.starts_with(&format!("{d}/")) && media(p)).cloned().collect());
                self.looks += n.into_inner();
                if !got.is_empty() {
                    self.out.push((self.ms, got));
                }
            }
        }
        fn all(&self) -> Vec<&str> {
            self.out.iter().flat_map(|x| &x.1).map(String::as_str).collect()
        }
    }

    #[test]
    fn quiet_files_come_out_in_time_as_one_batch() {
        let mut f = Fake::new();
        assert_eq!(f.q.next(f.now()), None);
        f.put("a.flac", file(1, false));
        f.run(1000);
        f.put("b.flac", file(1, false));
        f.put("舊.flac", Look::Missing);
        f.run(1000);
        f.put("a.flac", file(2, false));
        f.run(4000);
        assert_eq!(f.all(), ["a.flac", "b.flac", "舊.flac"]);
        assert!(f.out.len() == 1 && f.out[0].0 <= 2000 + 3100, "{:?}", f.out);
        assert!(f.q.is_empty() && f.q.next(f.now()).is_none() && f.looks <= 7);
    }

    #[test]
    fn growing_and_busy_files_wait() {
        let mut f = Fake::new();
        f.put("a.flac", file(9, true));
        f.run(120_000);
        assert!(f.out.is_empty() && f.looks < 12, "{}", f.looks);
        f.disk.insert("a.flac".into(), file(9, false));
        f.run(30_100); // 關閉時沒有通知，也會自己發現
        assert_eq!(f.all(), ["a.flac"]);
        f.out.clear();
        f.put("a.flac", file(9, true));
        f.run(120_000);
        f.put("a.flac", file(10, false)); // 有通知就馬上回到正常速度
        f.run(4000);
        assert_eq!(f.all(), ["a.flac"]);
        f.out.clear();
        // 沒有通知但大小一直在變
        f.put("b.flac", file(0, false));
        for i in 0..200 {
            f.disk.insert("b.flac".into(), file(i, false));
            f.run(500);
        }
        assert!(f.out.is_empty());
    }

    #[test]
    fn long_copy_shows_up_progressively() {
        let mut f = Fake::new();
        for i in 0..60 {
            f.put(&format!("{i:02}.flac"), file(1, false));
            f.run(1000);
        }
        assert!((5..=11).contains(&f.out.len()), "{:?}", f.out);
        f.run(5000);
        assert_eq!(f.all().len(), 60);
        // 其中一個一直沒寫完，不會拖住其他的
        f.out.clear();
        f.put("慢.flac", file(1, true));
        f.put("快.flac", file(1, false));
        f.run(10_000);
        assert_eq!(f.all(), ["快.flac"]);
        assert!(f.q.contains("慢.flac") && !f.q.contains("快.flac"));
    }

    #[test]
    fn unreadable_is_not_missing_and_deleting_pending_works() {
        let mut f = Fake::new();
        let under = format!("d{MAIN_SEPARATOR}a.flac");
        f.put(&under, Look::Unknown);
        f.run(100_000);
        assert!(f.out.is_empty() && f.looks < 12);
        f.put("d2/b.flac", file(1, true));
        f.run(1000);
        f.q.forget("d");
        assert_eq!(f.q.len(), 1);
        f.put("d2/b.flac", Look::Missing);
        f.run(4000);
        assert_eq!(f.all(), ["d2/b.flac"]);
    }

    #[test]
    fn directories_bring_their_files() {
        let mut f = Fake::new();
        f.disk.insert("d/1.flac".into(), file(1, false));
        f.disk.insert("d/x/2.flac".into(), file(1, false));
        f.disk.insert("d/x/2.txt".into(), file(1, false));
        f.put("d", Look::Dir);
        f.run(4000);
        assert_eq!(f.out, [(3000, vec!["d".to_string(), "d/1.flac".into(), "d/x/2.flac".into()])]);
        f.out.clear();
        f.disk.insert("d/1.flac".into(), file(1, true));
        f.put("d", Look::Dir);
        f.run(9500);
        assert!(!f.all().contains(&"d/1.flac") && f.all().contains(&"d") && f.q.contains("d/1.flac"));
    }

    #[test]
    fn fifty_thousand_paths_are_cheap() {
        let (mut f, t) = (Fake::new(), Instant::now());
        for i in 0..50_000u64 {
            f.put(&format!("{i}.flac"), file(1, false));
            f.put(&format!("{i}.flac"), file(2, false));
            if i % 1000 == 0 {
                f.run(100);
            }
        }
        f.run(6000);
        assert_eq!((f.all().len(), f.looks), (50_000, 100_000));
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    }

    #[test]
    fn real_look() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("一.flac");
        let s = p.to_str().unwrap();
        assert_eq!(look(s), Look::Missing);
        assert_eq!(look(tmp.path().to_str().unwrap()), Look::Dir);
        let h = fs::File::create(&p).unwrap();
        assert!(matches!(look(s), Look::File { size: 0, busy, .. } if busy == cfg!(windows)));
        drop(h);
        assert!(matches!(look(s), Look::File { size: 0, busy: false, .. }));
        let h = fs::File::open(&p).unwrap(); // 別人只是在讀（例如正在播放），不算還在寫
        assert!(matches!(look(s), Look::File { busy: false, .. }));
        drop(h);
        fs::write(tmp.path().join("一.txt"), "").unwrap();
        assert_eq!(list(tmp.path().to_str().unwrap()), [s]);
        if cfg!(windows) {
            let free = (b'D'..=b'Z').map(|c| format!("{}:\\", c as char)).find(|d| !Path::new(d).exists()).unwrap();
            assert_eq!(look(&format!("{free}a.flac")), Look::Unknown);
        }
    }

    /// 網路磁碟每看一個都要等：一批一起看，而且結果不能對錯檔案。
    #[test]
    fn slow_disks_are_asked_together() {
        for n in [0, 1, 8, 9, 100] {
            let items: Vec<usize> = (0..n).collect();
            assert_eq!(together(&items, |i| i * 2), items.iter().map(|i| i * 2).collect::<Vec<_>>());
        }
        let (now, most) = (std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
        let (t0, mut q) = (Instant::now(), Pending::new());
        q.note((0..200).map(|i| format!("{i:03}.flac")), t0);
        let look = |_: &str| {
            use std::sync::atomic::Ordering::SeqCst;
            most.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
            std::thread::sleep(Duration::from_millis(2));
            now.fetch_sub(1, SeqCst);
            Look::File { size: 1, mtime: 1.0, busy: false }
        };
        assert!(q.due(t0 + QUIET, look).is_empty(), "只看過一次，還不能算寫完");
        assert_eq!(q.due(t0 + QUIET * 2, look).len(), 200);
        let most = most.into_inner();
        assert!((2..=8).contains(&most), "同時 {most} 個");
    }
}
