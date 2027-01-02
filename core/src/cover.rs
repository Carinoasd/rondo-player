//! 一張專輯的封面在哪裡：音檔裡的優先，其次是資料夾裡的圖。只讀不寫。
use crate::tags;
use regex::Regex;
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex};

type R<T> = std::result::Result<T, String>;

const IMAGES: [&str; 8] = ["jpg", "jpeg", "png", "webp", "jfif", "jpe", "bmp", "gif"];
/// 是圖片，但沒有內建解碼。
const UNKNOWN: [&str; 8] = ["tif", "tiff", "avif", "heic", "heif", "jxl", "jp2", "psd"];
/// 一個資料夾最多試幾張，壞掉的圖再多也不會一直讀。
const TRIES: usize = 8;

/// 找到的封面；沒有時說明原因。
pub enum Hunted {
    Cover(String),
    /// 沒有，以及停在哪一步，存在 `cover_sig` 裡，「缺封面」會顯示：
    /// `none` 哪裡都沒有圖；`tag` 沒看到圖，但標籤有一段是壞的；
    /// `in:…` 有內嵌圖但用不了；`out:…` 資料夾裡有圖但用不了。
    /// 後面是圖片的格式，或 `bad`（不是圖片）、`link`（只有網址）、`big`（太大）。
    Not(String),
}

/// 記下來的原因是不是這一版會寫的。
pub fn is_why(s: &str) -> bool {
    matches!(s, "none" | "tag") || s.strip_prefix("in:").or_else(|| s.strip_prefix("out:")).is_some_and(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn blame(data: &[u8]) -> String {
    let link = |d: &[u8]| d.starts_with(b"http://") || d.starts_with(b"https://");
    tags::image_kind(data).unwrap_or(if link(data) { "link" } else { "bad" }).into()
}

/// 同時最多幾個在讀檔。縮圖用得到更多核心，但一起讀會讓傳統硬碟跳來跳去。
pub(crate) struct Disk(Mutex<usize>, Condvar);

struct Turn<'a>(&'a Disk);

impl Disk {
    pub fn new(n: usize) -> Self {
        Self(Mutex::new(n), Condvar::new())
    }

    pub fn read<T>(&self, f: impl FnOnce() -> T) -> T {
        let mut n = self.1.wait_while(crate::db::lock(&self.0), |n| *n == 0).unwrap_or_else(|e| e.into_inner());
        *n -= 1;
        drop(n);
        let _turn = Turn(self);
        f()
    }
}

/// 讀到一半出錯也要讓給下一個。
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *crate::db::lock(&self.0 .0) += 1;
        self.0 .1.notify_one();
    }
}

/// 去哪裡找。
#[derive(Default)]
pub struct Places {
    /// 先看的幾首
    pub first: Vec<PathBuf>,
    /// 專輯的資料夾；使用者合成一張的有好幾個，依序找
    pub folders: Vec<PathBuf>,
    /// 專輯裡全部的歌
    pub all: Vec<PathBuf>,
}

struct Image {
    /// 像封面的是 0，背面與側標是 2
    rank: u8,
    name: String,
    path: PathBuf,
    len: u64,
    at: f64,
    known: bool,
}

pub fn is_image(path: &str) -> bool {
    let e = tags::ext(path.rsplit(['/', '\\']).next().unwrap_or_default());
    IMAGES.contains(&e.as_str()) || UNKNOWN.contains(&e.as_str())
}

fn rank(low: &str) -> u8 {
    static BACK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"back|obi|spine|tray|inlay|inside|disc|disk|label|booklet|(?:^|[^a-z])cd|裏|帯|側|盤|背").expect("內建的規則"));
    if BACK.is_match(low) {
        2
    } else if ["cover", "folder", "front", "jacket", "ジャケ", "表紙"].iter().any(|x| low.contains(x)) {
        0
    } else {
        1
    }
}

/// 資料夾裡的圖片，沒有排序。
fn images(dir: &Path) -> R<Vec<Image>> {
    let list = fs::read_dir(dir).map_err(|e| format!("讀取失敗：{e}"))?;
    Ok(list.flatten().filter_map(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        if !is_image(&name) {
            return None;
        }
        // 看不到大小的照樣去讀，讀不到時下次再試
        let m = fs::metadata(e.path()).ok();
        if m.as_ref().is_some_and(|m| !m.is_file()) {
            return None;
        }
        let low = name.to_lowercase();
        let at = m.as_ref().and_then(|m| m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64());
        Some(Image { rank: rank(&low), known: IMAGES.contains(&tags::ext(&name).as_str()), path: e.path(), len: m.map_or(0, |m| m.len()), at, name })
    }).collect())
}

/// 專輯自己的資料夾：什麼圖都可以，檔名像封面的優先。
fn own(mut l: Vec<Image>) -> Vec<Image> {
    let old = |x: &Image| {
        let low = x.name.to_lowercase();
        (!["cover", "folder", "front", "jacket"].iter().any(|p| low.starts_with(p)), !["jpg", "jpeg", "png", "webp"].iter().any(|e| tags::ext(&low) == *e))
    };
    l.sort_by(|a, b| (old(a), &a.name).cmp(&(old(b), &b.name)));
    l
}

/// 掃圖的資料夾：檔名像封面的，沒有就是編號最前面的一張。只剩背面與側標時不猜。
fn scans(mut l: Vec<Image>) -> Vec<Image> {
    static ONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\D*0*1(?:\D|$)").expect("內建的規則"));
    let alone = l.iter().filter(|x| x.rank == 1).count() == 1;
    l.retain(|x| x.rank == 0 || x.rank == 1 && (alone || ONE.is_match(&x.name)));
    l.sort_by(|a, b| (a.rank, &a.name).cmp(&(b.rank, &b.name)));
    l
}

fn plain(l: Vec<Image>) -> Vec<Image> {
    let mut l: Vec<Image> = l.into_iter().filter(|x| ["cover", "folder", "front", "jacket"].iter().any(|p| x.name.to_lowercase().starts_with(p))).collect();
    l.sort_by(|a, b| a.name.cmp(&b.name));
    l
}

type Pick = fn(Vec<Image>) -> Vec<Image>;

/// 掃圖資料夾的名稱。
static ART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[\[(]?(?:scans?|art ?works?|arts?|covers?|bk|booklets?|images?|pictures?|jackets?|スキャン|ジャケット|画像|封面|圖片|图片)(?:$|[^a-z])").expect("內建的規則"));

/// 翻得動的一頁最大多少；整本的 PSD、TIFF 不收
const PAGE: u64 = 80 << 20;
/// 一張專輯最多幾頁
const PAGES: usize = 500;

/// 這幾個資料夾與裡面掃圖資料夾的每一頁：封面在前，其他照檔名的順序，數字照大小。只有封面一張時是空的。
/// `false` 的資料夾只看裡面的掃圖資料夾，它自己的圖不算。
pub(crate) fn pages(dirs: &[(PathBuf, bool)]) -> Vec<PathBuf> {
    let mut out: Vec<Image> = Vec::new();
    let mut take = |dir: &Path| {
        let mut l: Vec<Image> = images(dir).unwrap_or_default().into_iter().filter(|x| x.known && x.len > 0 && x.len <= PAGE).collect();
        l.sort_by_cached_key(|x| (x.rank != 0, nth(&x.name)));
        out.extend(l);
    };
    let inside = |dir: &Path, all: bool| {
        let mut l: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| (all || ART.is_match(&e.file_name().to_string_lossy())) && e.path().is_dir()).map(|e| e.path()).collect();
        l.sort_by_cached_key(|d| nth(&d.file_name().unwrap_or_default().to_string_lossy()));
        l
    };
    for (dir, own) in dirs {
        if *own {
            take(dir);
        }
        for art in inside(dir, false) {
            take(&art);
            // 「Scans/Disc 1」
            inside(&art, true).iter().for_each(|d| take(d));
        }
    }
    // cover.jpg 與 folder.jpg 常是同一張
    let mut seen = HashSet::new();
    out.retain(|x| x.rank != 0 || seen.insert(x.len));
    out.truncate(PAGES);
    if out.iter().filter(|x| x.rank != 0).count() == 0 { Vec::new() } else { out.into_iter().map(|x| x.path).collect() }
}

/// 「2」排在「10」前面。
fn nth(name: &str) -> Vec<(u64, String)> {
    let (mut out, mut rest) = (Vec::new(), name.to_lowercase());
    while !rest.is_empty() {
        let word: String = rest.chars().take_while(|c| !c.is_ascii_digit()).collect();
        let digits: String = rest[word.len()..].chars().take_while(char::is_ascii_digit).collect();
        rest.drain(..word.len() + digits.len());
        // 沒有數字的字排在有數字的後面沒有意義，先比字再比數字
        out.push((0, word));
        if !digits.is_empty() {
            out.push((digits.parse().unwrap_or(u64::MAX), String::new()));
        }
    }
    out
}

impl Places {
    /// 專輯資料夾以外還可以看的地方：多片裝各片的資料夾；更不確定的。
    fn near(&self) -> (Vec<PathBuf>, Vec<(PathBuf, Pick)>) {
        static FORMAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[\[(]?(?:flac|wave?|alac|m4a|aac|mp3|dsd|dsf|dff|hi-?res|\d\d ?-?(?:bit|\d\d))").expect("內建的規則"));
        let mut met: HashSet<&Path> = self.folders.iter().map(PathBuf::as_path).collect();
        let discs: Vec<&Path> = self.all.iter().filter_map(|t| t.parent()).filter(|d| met.insert(d)).collect();
        let mut out: Vec<(PathBuf, Pick)> = Vec::new();
        for dir in self.folders.iter().map(PathBuf::as_path).chain(discs.iter().copied()) {
            let mut l: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten()
                .filter(|e| ART.is_match(&e.file_name().to_string_lossy()) && e.path().is_dir()).map(|e| e.path()).collect();
            l.sort();
            out.extend(l.into_iter().map(|d| (d, scans as Pick)));
        }
        // 音檔放在「專輯\FLAC」裡，圖在外面。別的上層是演出者或整個音樂庫，不能看
        for dir in &self.folders {
            if let (Some(name), Some(up)) = (dir.file_name(), dir.parent()) {
                if FORMAT.is_match(&name.to_string_lossy()) {
                    out.push((up.into(), plain as Pick));
                }
            }
        }
        (discs.into_iter().map(Path::to_path_buf).collect(), out)
    }

    /// 現在看得到哪些圖：和上次一樣就不必再找。資料夾讀不到時是 None。
    pub fn trace(&self) -> Option<String> {
        let mut h = Sha1::new();
        let mut add = |l: Vec<Image>| {
            let mut l: Vec<String> = l.into_iter().map(|x| format!("{}|{}|{}\n", x.path.display(), x.len, x.at)).collect();
            l.sort();
            l.iter().for_each(|x| h.update(x));
        };
        let (discs, far) = self.near();
        for dir in self.folders.iter().chain(&discs).chain(far.iter().map(|x| &x.0)) {
            add(images(dir).ok()?);
        }
        Some(h.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect())
    }

    /// 檔案讀不到或縮圖存不進去、又沒有別的可用時是 Err，下次再做。
    pub fn find(&self, cache: &Path) -> R<Hunted> {
        self.find_by(cache, &Disk::new(1))
    }

    /// 讀檔要排隊，做縮圖不用。
    pub(crate) fn find_by(&self, cache: &Path, disk: &Disk) -> R<Hunted> {
        let mut hunt = Hunt { cache, disk, lost: None, inside: None, outside: None, torn: false };
        if let Some(c) = hunt.songs(self.first.iter()) {
            return Ok(Hunted::Cover(c));
        }
        for dir in &self.folders {
            if let Some(c) = hunt.folder(dir, own) {
                return Ok(Hunted::Cover(c));
            }
        }
        // 讀不到的可能就是平常用的那張，先不找更遠的地方
        if let Some(e) = hunt.lost {
            return Err(e);
        }
        let (discs, far) = disk.read(|| self.near());
        for dir in &discs {
            if let Some(c) = hunt.folder(dir, own) {
                return Ok(Hunted::Cover(c));
            }
        }
        if let Some(c) = hunt.songs(self.all.iter().filter(|t| !self.first.contains(t))) {
            return Ok(Hunted::Cover(c));
        }
        for (dir, pick) in &far {
            if let Some(c) = hunt.folder(dir, *pick) {
                return Ok(Hunted::Cover(c));
            }
        }
        // 要多讀幾 MB，只試第一首
        if let Some(p) = self.first.first().filter(|_| hunt.lost.is_none()) {
            match disk.read(|| tags::rough_picture(p)) {
                Ok(Some(d)) => if let Some(c) = hunt.keep(&d, true) {
                    return Ok(Hunted::Cover(c));
                }
                Ok(None) => {}
                Err(e) => hunt.lost = Some(e),
            }
        }
        match hunt.lost {
            Some(e) => Err(e),
            None => Ok(Hunted::Not(match (hunt.inside, hunt.torn, hunt.outside) {
                (Some(k), ..) => format!("in:{k}"),
                (_, true, _) => "tag".into(),
                (.., Some(k)) => format!("out:{k}"),
                _ => "none".into(),
            })),
        }
    }
}

struct Hunt<'a> {
    cache: &'a Path,
    disk: &'a Disk,
    lost: Option<String>,
    /// 第一張用不了的圖是什麼：音檔裡的、資料夾裡的
    inside: Option<String>,
    outside: Option<String>,
    torn: bool,
}

impl Hunt<'_> {
    fn keep(&mut self, data: &[u8], inside: bool) -> Option<String> {
        match tags::local_image(data, self.cache) {
            Ok(None) => {
                let why = if inside { &mut self.inside } else { &mut self.outside };
                why.get_or_insert_with(|| blame(data));
            }
            Ok(hash) => return hash,
            Err(e) => self.lost = Some(e),
        }
        None
    }

    fn songs<'p>(&mut self, list: impl Iterator<Item = &'p PathBuf>) -> Option<String> {
        for p in list {
            let found = match self.disk.read(|| tags::pictures(p)) {
                Ok(f) => f,
                Err(e) => {
                    self.lost = Some(e);
                    continue;
                }
            };
            self.torn |= found.torn;
            if found.big {
                self.inside.get_or_insert_with(|| "big".into());
            }
            // 正面封面壞了，就用同一首歌裡的下一張
            for d in found.sorted() {
                if let Some(c) = self.keep(&d, true) {
                    return Some(c);
                }
            }
        }
        None
    }

    fn folder(&mut self, dir: &Path, pick: Pick) -> Option<String> {
        let list = match self.disk.read(|| images(dir)) {
            Ok(l) => pick(l),
            Err(e) => {
                self.lost = Some(e);
                return None;
            }
        };
        // 太大的不會是封面，讀進來只會耗盡記憶體
        if let Some(x) = list.iter().find(|x| !x.known || x.len > tags::MAX_IMAGE) {
            self.outside.get_or_insert_with(|| if x.known { "big".into() } else { tags::ext(&x.name) });
        }
        for x in list.iter().filter(|x| x.known && x.len <= tags::MAX_IMAGE).take(TRIES) {
            match self.disk.read(|| fs::read(&x.path)) {
                // 還在複製的檔案一開始是空的
                Ok(d) if d.is_empty() => {}
                Ok(d) => if let Some(c) = self.keep(&d, false) {
                    return Some(c);
                }
                Err(e) => self.lost = Some(format!("讀取失敗：{e}")),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同時讀檔的不超過上限；有一個出錯也不會少一個名額。
    #[test]
    fn readers_take_turns() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let (disk, now, most) = (Disk::new(2), AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|s| {
            for i in 0..6 {
                let (disk, now, most) = (&disk, &now, &most);
                s.spawn(move || for k in 0..20 {
                    let _ = std::panic::catch_unwind(|| disk.read(|| {
                        most.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
                        std::thread::sleep(std::time::Duration::from_micros(200));
                        now.fetch_sub(1, SeqCst);
                        assert!(i + k != 7, "故意");
                    }));
                });
            }
        });
        assert_eq!((most.load(SeqCst), *disk.0.lock().unwrap()), (2, 2));
    }

    #[test]
    fn scans_are_not_guessed_wildly() {
        let pick = |names: &[&str]| {
            let l = names.iter().map(|n| Image { rank: rank(&n.to_lowercase()), name: n.to_string(), path: n.into(), len: 1, at: 0.0, known: true }).collect();
            scans(l).first().map(|x| x.name.clone())
        };
        for (names, want) in [
            (&["Back.jpg", "Front.jpg"][..], Some("Front.jpg")), (&["001.png", "002.png", "010.png"], Some("001.png")), (&["BK-01.jpg", "BK-02.jpg"], Some("BK-01.jpg")),
            (&["back cover.jpg", "CD.jpg", "obi.jpg"], None), (&["x.jpg", "y.jpg"], None), (&["scan.jpg", "Disc.jpg"], Some("scan.jpg")), (&["ジャケット表.jpg", "ジャケット裏.jpg"], Some("ジャケット表.jpg")),
        ] {
            assert_eq!(pick(names).as_deref(), want, "{names:?}");
        }
        assert!(is_image(r"D:\a\Cover.JFIF") && is_image("/a/x.avif") && !is_image("/a/x.flac") && !is_image("/a.png/x"));
    }
}
