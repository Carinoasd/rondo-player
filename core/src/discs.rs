//! 多片套裝：分在好幾個資料夾、各自是一張專輯的，看得出是同一套的第幾片時，當成一張來顯示與播放。
//!
//! 結果（`lb_disc`）是推導出來的，每次整理之後重算。專輯、歌、更正、標籤、配對都留在各片自己的鍵上，隨時換得回來。
//! 使用者自己排的記在 `lb_box`；合併、拆開、選過版本的（`lb_edition` 裡有的）不自動排。
//!
//! 「…CD1」「…CD2」也可能是分開賣的兩張，所以名稱、演出者、年份、集數有一項對不上，或內容重複，就照舊分開。
use crate::editions::{alike, letters, plain, volumes, Album};
use crate::folders::natural;
use crate::library::{self as lib, load_tags, Result};
use crate::names;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::cell::OnceCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, MAIN_SEPARATOR as S};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

/// `lb_box`：使用者說同名的這幾張是同一套；`-` 開頭的是拆開了，不要自動排。
/// `lb_disc`：這張專輯算在 `main` 那張裡；`no` 是第幾片，空的照每一首自己的碟號；`title` 是整套的名稱；`artist` 是整套的演出者看哪一片，空的是群星。
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lb_box(key TEXT PRIMARY KEY, box TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS lb_disc(album_id INTEGER PRIMARY KEY, main INT NOT NULL, pos INT NOT NULL, no INT, title TEXT NOT NULL, artist INT);
CREATE INDEX IF NOT EXISTS lb_disc_main ON lb_disc(main,pos);
";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ---------- 名稱裡的第幾片 ----------

/// 可能寫了第幾片。每張專輯都要看，大多沒有寫，先用便宜的方法跳過。
fn hinted(text: &str) -> bool {
    let half = |c: char| if ('！'..='～').contains(&c) { char::from_u32(c as u32 - 0xFEE0).unwrap_or(c) } else { c };
    let low: String = text.chars().map(|c| half(c).to_ascii_lowercase()).collect();
    ["cd", "disc", "disk", "ディスク", "ﾃﾞｨｽｸ", "枚", "碟", "片", "張", "张"].iter().any(|w| low.contains(w))
}

/// 名稱裡沒有第幾片與品番可以拿掉。
pub(crate) fn clean(title: &str) -> bool {
    !title.contains(['[', '(', '【', '［', '（']) && !hinted(title)
}

/// 名稱裡寫的第幾片：前面的字、第幾片、後面的字。
///
/// 「ドラマCD 2」的 2 是第二集，不是第二片；「CD 16-44」是格式。
pub(crate) fn mark(text: &str) -> Option<(String, i64, String)> {
    static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:^|[\s\[(【（_\-~〜/.,、・:|])(?:disc|disk|cd|ディスク|光碟)[\s._#-]*(\d+)|第\s*(\d+|[一二三四五六七八九十]{1,3})\s*[枚碟片張张]目?|(\d+|[一二三四五六七八九十]{1,3})\s*枚目").expect("內建的規則"));
    static RATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-/x×.]\d").expect("內建的規則"));
    static TOTAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*/\s*(\d{1,3})(?:[^\d.]|$)").expect("內建的規則"));
    if !hinted(text) {
        return None;
    }
    let t: String = text.nfkc().collect();
    let found = MARK.captures_iter(&t).find_map(|c| {
        let (all, n) = (c.get(0)?, c.iter().skip(1).flatten().next()?);
        let (before, after) = (&t[..all.start()], &t[all.end()..]);
        let no = number(n.as_str()).filter(|x| (1..1000).contains(x))?;
        let total = TOTAL.captures(after).and_then(|m| m[1].parse().ok()).filter(|m: &i64| *m >= no && !matches!(*m, 44 | 48 | 88 | 96 | 176 | 192));
        // 「CD2枚組」是共幾片；「第二張專輯」「一枚目アルバム」後面直接接著字，是另一張
        let (cd, rest) = (c.get(1).is_some(), after.trim_start_matches("枚目"));
        let word = !cd || rest.len() < after.len();
        let stuck = rest.starts_with(|c: char| if word { c.is_alphanumeric() } else { c.is_ascii_alphanumeric() }) || !word && after.trim_start().starts_with('枚') || total.is_none() && RATE.is_match(after);
        if stuck || cd && (COMPOUND.is_match(before) || SPEC.is_match(before)) {
            return None;
        }
        let after = if total.is_some() { TOTAL.replace(after, " ").into_owned() } else { rest.into() };
        Some((before.trim_matches(|c: char| c.is_whitespace() || EDGE.contains(&c)).to_string(), no, trim(&after)))
    });
    found
}

/// 「12」或「十二」。
fn number(s: &str) -> Option<i64> {
    let one = |s: &str| "一二三四五六七八九".chars().position(|c| s.chars().eq([c])).map(|n| n as i64 + 1);
    match s.split_once('十') {
        Some((a, b)) => Some(if a.is_empty() { 1 } else { one(a)? } * 10 + if b.is_empty() { 0 } else { one(b)? }),
        None => s.parse().ok().or_else(|| one(s)),
    }
}

/// 後面接 CD 時是另一種東西的名稱：「ドラマCD」「Character Song CD」。
static COMPOUND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:ドラマ|朗[読讀读]|ソング|ラジオ|キャラクター|キャラ|トーク|イメージ|ミニ|シングル|ボーナス|ボイス|スペシャル|特典|drama|song|radio|character|talk|image|mini|single|bonus|voice|special|premium|mix|dj|web)[\s\[(・_-]*$").expect("內建的規則"));
/// 光碟的規格：「Blu-spec CD2」「SHM-CD」「HQ-CD」。
static SPEC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:spec|shm|hq)[\s-]*$").expect("內建的規則"));
const EDGE: &[char] = &['-', '~', '〜', '～', ':', '_', '.', ',', '、', '・', '/', '|', '+', '&'];

/// 去掉頭尾的標點、落單的括號，以及包住整段的一對括號。
fn trim(s: &str) -> String {
    const PAIR: [(char, char); 6] = [('(', ')'), ('[', ']'), ('【', '】'), ('「', '」'), ('『', '』'), ('<', '>')];
    let (mut open, mut lone): (Vec<(usize, char)>, BTreeSet<usize>) = Default::default();
    for (i, c) in s.char_indices() {
        if let Some((_, z)) = PAIR.iter().find(|p| p.0 == c) {
            open.push((i, *z));
        } else if PAIR.iter().any(|p| p.1 == c) && open.pop_if(|o| o.1 == c).is_none() {
            lone.insert(i);
        }
    }
    lone.extend(open.iter().map(|o| o.0));
    let s: String = s.char_indices().filter(|(i, _)| !lone.contains(i)).map(|x| x.1).collect();
    let edge = |s: &str| s.trim_matches(|c: char| c.is_whitespace() || EDGE.contains(&c)).to_string();
    let s = edge(&s);
    let inner = PAIR.iter().find_map(|(a, z)| s.strip_prefix(*a)?.strip_suffix(*z).filter(|m| !m.contains([*a, *z])));
    inner.map_or(s.clone(), edge)
}

/// 品番：英文字母加三位以上的數字。
static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:^|[^A-Za-z0-9])([A-Z]{2,6})-?(\d{3,6})(?:[^A-Za-z0-9]|$)").expect("內建的規則"));

/// 這段文字裡唯一的品番，字母與數字。寫了好幾個或一段範圍的是整套的，不算。
fn code(text: &str) -> Option<(String, String)> {
    let t: String = text.nfkc().collect();
    let mut all = BTreeSet::new();
    let mut at = 0;
    // 前後的符號是共用的，所以從數字後面接著找
    while let Some(c) = CODE.captures_at(&t, at) {
        if !matches!(&c[1], "VOL" | "NO" | "EP" | "SP" | "CD" | "DISC" | "DISK" | "PART" | "SIDE" | "TYPE" | "TRACK" | "FLAC" | "ALAC" | "WAV" | "DSD" | "SACD") {
            all.insert((c[1].to_string(), c[2].to_string()));
        }
        at = c.get(2)?.end();
        if t[at..].starts_with(['~', '〜', '～']) {
            return None;
        }
    }
    if all.len() == 1 { all.pop_first() } else { None }
}

/// 資料夾名稱只留文字：拿掉第幾片（連同後面的字）與品番，用來看是不是同一套。
fn stem(folder: &str) -> String {
    if bare(folder).is_some() {
        return String::new();
    }
    let t = mark(folder).map_or_else(|| folder.nfkc().collect(), |m| m.0);
    Some(CODE.replace_all(&t, " ")).filter(|t| !t.trim().is_empty()).map(|t| letters(&t)).unwrap_or_default()
}

/// 拿掉第幾片，其他的字都留著。
pub(crate) fn unmarked(text: &str) -> String {
    mark(text).map_or_else(|| text.nfkc().collect(), |(a, _, b)| format!("{a} {b}"))
}

/// 名稱與資料夾裡的集數，國字也算；「Disc 1 第一部」後面的是這一片的名字，不算。「ドラマCD 2」這種 CD 後面的數字也是集數。
fn episodes(text: &str) -> BTreeSet<String> {
    static LATER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)(?:cd|disc|disk|ディスク)[\s._#-]*(\d{1,3})(?:[^\d]|$)").expect("內建的規則"));
    static HAN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"第([一二三四五六七八九十]{1,3})").expect("內建的規則"));
    let t = mark(text).map(|m| m.0).filter(|t| !letters(t).is_empty()).unwrap_or_else(|| unmarked(text));
    let t = HAN.replace_all(&t, |c: &regex::Captures| number(&c[1]).map_or(c[0].to_string(), |n| format!("第{n}"))).into_owned();
    let mut v = volumes(&t);
    v.extend(LATER.captures_iter(&t).filter(|c| COMPOUND.is_match(&t[..c.get(0).map_or(0, |m| m.start())])).map(|c| format!("CD{}", c[1].trim_start_matches('0'))));
    v
}

// ---------- 一片上的線索 ----------

/// 判斷第幾片要看的，除了 `Album` 本來就有的以外。
#[derive(Default)]
pub(crate) struct Clue {
    pub dir: String,
    /// 更正之後的年份與標籤原本的
    pub year: Option<i64>,
    tagged: Option<i64>,
    /// 每一片各有幾首；沒寫碟號的算第一片
    pub songs: BTreeMap<i64, i64>,
    /// 沒寫碟號的有幾首；只有 `few` 的才去數
    pub blank: i64,
    /// 副檔名、取樣率、位元數：同名的兩整套用來分開
    pub form: (String, i64, i64),
    /// 專輯標籤原本的名稱（清單上的名稱已經去掉 Disc 1）
    pub raw: String,
    pub code: String,
    pub mb: Option<String>,
    /// 有寫專輯演出者；`named` 是寫的不是群星
    by: bool,
    named: bool,
    told: OnceCell<Told>,
}

type Told = std::result::Result<Option<i64>, ()>;

/// 整個資料夾名稱就是「1」「02」。
fn bare(folder: &str) -> Option<i64> {
    Some(folder).filter(|f| f.len() < 3).and_then(|f| f.parse().ok()).filter(|n| *n > 0)
}

/// 「海CD1」沒有空格的，專輯標籤就是前面那幾個字才算；「朗読CD1」可能是分開賣的第一集。
fn glued(folder: &str, raw: &str) -> Option<i64> {
    static GLUED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(.*[^\s\[(【（_-])\s?(?:disc|disk|cd|ディスク)\s?(\d{1,2})(?:[\s\[(【（]|$)").expect("內建的規則"));
    let t: String = Some(folder).filter(|f| hinted(f))?.nfkc().collect();
    let c = GLUED.captures(&t)?;
    c[2].parse().ok().filter(|n| *n > 0 && !raw.is_empty() && stem(&c[1]) == name(raw))
}

/// 資料夾與專輯標籤寫的第幾片。兩處說的不同是 `Err`。
fn told(folder: &str, raw: &str) -> Told {
    match [bare(folder).or_else(|| mark(folder).map(|m| m.1)).or_else(|| glued(folder, raw)), mark(raw).map(|m| m.1)] {
        [Some(a), Some(b)] if a != b => Err(()),
        [a, b] => Ok(a.or(b)),
    }
}

impl Clue {
    pub fn new(dir: String, year: Option<i64>) -> Self {
        Self { dir, year, ..Self::default() }
    }

    /// 從這一片第一首的 tag 補上其餘的。
    pub fn read(&mut self, tags: &str) {
        let t = load_tags(tags);
        let text = |k: &str| t.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        (self.raw, self.code, self.mb) = (text("album"), text("catalog"), Some(text("mb_album").trim().to_ascii_lowercase()).filter(|x| !x.is_empty()));
        self.tagged = t.get("year").and_then(Value::as_i64);
        let by = crate::index::list(&t, "albumartist").join(" , ");
        (self.by, self.named) = (!by.trim().is_empty(), !names::parse(&[&by], true).is_empty());
    }

    pub fn folder(&self) -> &str {
        self.dir.rsplit(S).next().unwrap_or_default()
    }

    fn up(&self) -> &str {
        self.dir.rsplit_once(S).map_or("", |x| x.0)
    }

    fn said(&self) -> Told {
        *self.told.get_or_init(|| told(self.folder(), &self.raw))
    }

    fn code(&self) -> Option<(String, i64)> {
        let (name, n) = [&self.code, self.folder(), &self.raw].into_iter().find_map(code)?;
        Some((name, n.parse().ok()?))
    }

    /// 只有少數幾首是第一片，其他的都是另一片：可能是漏寫碟號。
    pub fn few(&self) -> bool {
        self.songs.len() == 2 && self.songs.get(&1).is_some_and(|n| n * 4 <= self.songs.values().sum::<i64>())
    }

    /// 碟號標籤寫的有哪幾片。少數幾首漏寫的，照其他的算；寫了 1 的就是第一片。
    fn discs(&self) -> BTreeSet<i64> {
        let lost = self.few() && self.songs.get(&1) == Some(&self.blank);
        self.songs.keys().copied().filter(|d| *d != 1 || !lost).collect()
    }

    /// 碟號標籤、資料夾、專輯名稱說的第幾片；資料夾裡有好幾片的都算。都沒寫的當成第一片，說得不同的是 `Err`。
    fn written(&self) -> std::result::Result<BTreeSet<i64>, ()> {
        let discs = self.discs();
        match self.said()? {
            Some(n) if discs.len() == 1 && (discs.contains(&n) || discs.contains(&1)) => Ok(BTreeSet::from([n])),
            Some(_) => Err(()),
            None => Ok(discs),
        }
    }

    /// 確實寫了的；只有碟號標籤的 1 可能是沒寫。
    fn sure(&self) -> Option<BTreeSet<i64>> {
        self.written().ok().filter(|d| d.iter().any(|n| *n > 1) || self.said() == Ok(Some(1)))
    }
}

/// 有幾首沒寫碟號：標籤沒有、沒有更正過，也不在「Disc 1」資料夾裡（專輯的資料夾是它的上一層）。
pub(crate) fn blank(db: &Connection, id: i64) -> rusqlite::Result<i64> {
    let mut q = db.prepare_cached("SELECT t.path,COALESCE(a.folder,'') FROM tracks t JOIN albums a ON a.id=t.album_id JOIN files f ON f.id=t.id WHERE t.album_id=? AND COALESCE(CASE WHEN json_valid(f.tags) THEN f.tags->>'$.disc' END,0)=0
        AND NOT EXISTS(SELECT 1 FROM lb_edit e WHERE e.kind='track' AND e.key=t.path AND e.field='disc')")?;
    let rows = q.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows.iter().filter(|(path, folder)| Path::new(path).parent() == Some(Path::new(folder))).count() as i64)
}

/// 名稱對得上才可能是同一套。括號外的品番樣式可能就是名稱，不拿掉。
pub(crate) fn name(title: &str) -> String {
    static BRACKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\[(【]\s*[A-Z]{2,6}-\d{3,6}\s*[\])】]").expect("內建的規則"));
    let t = whole_name(title).nfkc().collect::<String>();
    let t = BRACKET.replace_all(&t, " ");
    if t.trim().is_empty() { String::new() } else { letters(&t) }
}

/// 整套的名稱：「套裝 Disc 1 本編」的「套裝」。全形半形照原本的寫法。
fn whole_name(title: &str) -> String {
    let Some((front, ..)) = mark(title).filter(|m| !letters(&m.0).is_empty()) else { return title.into() };
    let cut = title.char_indices().map(|(i, c)| &title[..i + c.len_utf8()]).find(|s| s.nfkc().collect::<String>().trim_start().starts_with(&front));
    cut.map_or(front, |s| s.trim().into())
}

// ---------- 判斷 ----------

/// 拆開的，`lb_box` 的名稱用它開頭。
pub(crate) const OFF: char = '-';

/// 一套：在清單裡的第幾個，以及是第幾片（空的照每一首自己的碟號）。第一片在前。
pub(crate) struct Set {
    pub list: Vec<(usize, Option<i64>)>,
    pub title: String,
    /// 整套的演出者看哪一張；沒有就是群星
    pub artist: Option<usize>,
}

type Rows<'a> = Vec<(usize, &'a Album)>;
/// 每一張各是第幾片，順序和 `Rows` 相同。
type Nos = Vec<Option<i64>>;

/// 找出每一套。使用者排的一定算；自動的只要裡面有一張是使用者決定過的，整套就不動。
pub(crate) fn find(all: &[Album]) -> Vec<Set> {
    let (mut own, mut by): (BTreeMap<&str, Rows>, BTreeMap<&str, Rows>) = Default::default();
    for (i, a) in all.iter().enumerate() {
        match &a.boxed {
            Some(b) if !b.starts_with(OFF) => own.entry(b).or_default().push((i, a)),
            _ if a.stem.is_empty() => {}
            _ => by.entry(&a.stem).or_default().push((i, a)),
        }
    }
    let mut out: Vec<Set> = own.into_values().filter(|l| l.len() > 1).map(|l| { let l = one_each(l); let n = arrange(&l); set(l, n) }).collect();
    let mut auto: Vec<(Rows, Nos)> = by.into_values().filter(|l| l.len() > 1).flat_map(together).flat_map(|l| sort_out(l, 0)).filter(|(l, _)| l.iter().all(|x| !x.1.touched)).collect();
    keep_pairs(all, &out, &mut auto);
    out.extend(auto.into_iter().map(|(l, n)| set(l, n)));
    out
}

/// CD 版與高解析版都分片放、一片一片成對時，兩邊要一起排：只排一邊，另一邊就散成一張一張的。
/// 所以有一片的版本是使用者決定過的，或各片的版本沒有排在一起，這一套就不排；不排的又成了別套沒排的版本，要看到沒有變動為止。
fn keep_pairs(all: &[Album], own: &[Set], auto: &mut Vec<(Rows, Nos)>) {
    let mut named: HashMap<&str, Vec<usize>> = HashMap::new();
    if !auto.is_empty() {
        all.iter().enumerate().for_each(|(i, a)| named.entry(&a.core).or_default().push(i));
    }
    // 每一套裡的第幾片，和外面的哪一張是版本
    let pairs = |l: &Rows| -> Vec<(usize, usize)> {
        let near = |a: &Album| named[a.core.as_str()].iter().copied().filter(|j| l.iter().all(|x| x.0 != *j) && alike(a, &all[*j])).collect::<Vec<_>>();
        l.iter().flat_map(|(i, a)| near(a).into_iter().map(move |j| (*i, j))).collect()
    };
    let mut list: Vec<_> = std::mem::take(auto).into_iter().map(|x| (pairs(&x.0), x)).collect();
    loop {
        let sets = own.iter().map(|s| s.list.iter().map(|x| x.0).collect::<Vec<_>>()).chain(list.iter().map(|x| x.1 .0.iter().map(|y| y.0).collect()));
        let home: HashMap<usize, usize> = sets.enumerate().flat_map(|(n, l)| l.into_iter().map(move |i| (i, all.len() + n))).collect();
        let n = list.len();
        list.retain(|(pairs, _)| {
            let mut with: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
            pairs.iter().for_each(|(i, j)| { with.entry(home.get(j).copied().unwrap_or(*j)).or_default().insert(*i); });
            pairs.iter().all(|(_, j)| home.contains_key(j) || !all[*j].touched) && with.values().all(|a| with.values().all(|b| a.is_subset(b) || b.is_subset(a)))
        });
        if list.len() == n {
            break;
        }
    }
    auto.extend(list.into_iter().map(|x| x.1));
}

/// 同一片有好幾份的（CD 與下載版，或都寫著 CD3），留音質最好的那份，其他的之後歸成版本。只有同一片時都留著。
fn one_each(list: Rows) -> Rows {
    let copy = |a: &Album, b: &Album| alike(a, b) && (a.clue.form != b.clue.form || a.clue.sure().is_some_and(|n| Some(n) == b.clue.sure()));
    let mut best = list.clone();
    best.sort_by_key(|x| (Reverse((x.1.quality, x.1.n)), x.0));
    let mut out: Rows = Vec::new();
    for x in best {
        if !out.iter().any(|y| copy(x.1, y.1)) {
            out.push(x);
        }
    }
    out.sort_by_key(|x| x.0);
    if out.len() > 1 { out } else { list }
}

fn set(list: Rows, no: Nos) -> Set {
    let mut l: Vec<(i64, usize, Option<i64>, &Album)> = list.into_iter().zip(no).map(|((i, a), n)| (n.or(a.clue.discs().first().copied()).unwrap_or(1), i, n, a)).collect();
    l.sort_by_key(|x| (x.0, x.3.id));
    // 和放在同一個資料夾的一樣：先看寫明專輯演出者的，最多首的那位；都沒寫時要佔六成以上
    let most = |named: bool| {
        let n = |a: &Album| l.iter().filter(|x| x.3.clue.named >= named && singer(x.3) == singer(a)).map(|x| x.3.n).sum::<i64>();
        l.iter().filter(|x| x.3.clue.named >= named).map(|x| (n(x.3), x)).min_by_key(|x| Reverse(x.0)).filter(|x| singer(x.1 .3).is_ok())
    };
    let all: i64 = l.iter().map(|x| x.3.n).sum();
    let artist = most(true).or_else(|| most(false).filter(|x| x.0 * 10 >= all * 6)).map(|x| x.1 .1);
    Set { title: whole_name(&l[0].3.title), artist, list: l.into_iter().map(|x| (x.1, x.2)).collect() }
}

/// 專輯的演出者；沒有連到人的看文字。
fn singer(a: &Album) -> std::result::Result<&BTreeSet<i64>, &str> {
    if a.who.is_empty() { Err(&a.text) } else { Ok(&a.who) }
}

/// 放在一起的：同一層的資料夾，或一個在另一個裡面。MusicBrainz 的發行編號相同時，放在哪裡都算。
fn together(list: Rows) -> Vec<Rows> {
    let mut at: HashMap<&str, usize> = HashMap::new();
    let mut to: Vec<usize> = (0..list.len()).collect();
    fn top(to: &mut [usize], mut i: usize) -> usize {
        while to[i] != i {
            to[i] = to[to[i]];
            i = to[i];
        }
        i
    }
    for (n, (_, a)) in list.iter().enumerate() {
        for place in [a.clue.dir.as_str(), a.clue.up()].into_iter().chain(a.clue.mb.as_deref()) {
            let first = *at.entry(place).or_insert(n);
            let (x, y) = (top(&mut to, first), top(&mut to, n));
            to[x.max(y)] = x.min(y);
        }
    }
    let mut out: BTreeMap<usize, Rows> = BTreeMap::new();
    for (n, x) in list.into_iter().enumerate() {
        out.entry(top(&mut to, n)).or_default().push(x);
    }
    out.into_values().filter(|l| l.len() > 1).collect()
}

/// 整群看不出來時，可能是好幾套放在一起，或混了別的東西：依演出者、音質、有沒有寫第幾片與資料夾名稱一步一步分開再看，
/// 最後看是不是有一片放了兩份。
fn sort_out(list: Rows, step: usize) -> Vec<(Rows, Nos)> {
    if list.len() < 2 {
        return Vec::new();
    }
    if let Some(n) = judge(&list) {
        return vec![(list, n)];
    }
    // 全部都是第一片、又沒有兩個品番的，怎麼分都一樣
    let first = |a: &Album| a.clue.discs().iter().all(|d| *d < 2) && matches!(a.clue.said(), Ok(None | Some(1)));
    if list.iter().all(|x| first(x.1)) && list.iter().filter(|x| x.1.clue.code().is_some()).nth(1).is_none() {
        return Vec::new();
    }
    let key = |a: &Album| {
        let stem = stem(a.clue.folder());
        match step {
            0 => format!("{:?}", singer(a)),
            1 => format!("{:?}", a.clue.form),
            // 數字先不看：「[LACA-1] 海」「[LACA-2] 海」和單曲「[LACM-3] 海」
            2 => format!("{} {} {}", a.clue.said() == Ok(None), a.clue.code().unwrap_or_default().0, stem.replace(char::is_numeric, "")),
            _ => stem,
        }
    };
    if step > 3 {
        let (n, list) = (list.len(), one_each(list));
        return if list.len() < n { judge(&list).map(|n| (list, n)).into_iter().collect() } else { Vec::new() };
    }
    let mut by: BTreeMap<String, Rows> = BTreeMap::new();
    for x in list {
        by.entry(key(x.1)).or_default().push(x);
    }
    by.into_values().flat_map(|l| sort_out(l, step + 1)).collect()
}

/// 是同一套時，各是第幾片。
fn judge(list: &Rows) -> Option<Nos> {
    let (_, first) = list[0];
    let no = numbers(list);
    // MusicBrainz 說是同一次發行的各片，或是不同次的
    let releases: BTreeSet<Option<&str>> = list.iter().map(|x| x.1.clue.mb.as_deref()).collect();
    if releases.len() == 1 && first.clue.mb.is_some() && no.is_some() {
        return no;
    }
    if releases.iter().flatten().nth(1).is_some() {
        return None;
    }
    let codes: Option<Vec<(String, i64)>> = list.iter().map(|x| x.1.clue.code()).collect();
    let no = no.or_else(|| in_a_row(list, codes.as_deref()?))?;
    // 演出者要相同。沒寫專輯演出者時是從各首猜的，每一片可能不同，也可能都不知道；這時資料夾名稱要相同
    let known = |a: &Album| a.clue.by || !a.who.is_empty();
    let guessed = || list.iter().all(|(_, a)| !a.clue.by && stem(a.clue.folder()) == stem(first.clue.folder()));
    if list.iter().any(|(_, a)| !known(a) || singer(a) != singer(first)) && !guessed() {
        return None;
    }
    // 年份看標籤的，或更正之後的：改過整套的年份，後來加進的那片還是原本的
    let years = |f: fn(&Clue) -> Option<i64>| list.iter().filter_map(|x| f(&x.1.clue)).filter(|y| *y > 0).collect::<BTreeSet<_>>().len();
    let parts = |a: &Album| [a.clue.folder(), &a.clue.raw, &a.title].map(episodes);
    if years(|c| c.year) > 1 && years(|c| c.tagged) > 1 || list.iter().any(|(_, a)| parts(a) != parts(first)) {
        return None;
    }
    // 品番差太遠，是分開賣的
    if codes.is_some_and(|c| c.iter().any(|x| x.0 == c[0].0 && (x.1 - c[0].1).abs() > list.len() as i64 * 2 + 10)) {
        return None;
    }
    // 內容相同的是版本
    let same = |i: usize| list[..i].iter().any(|y| alike(list[i].1, y.1));
    (!(1..list.len()).any(same)).then_some(no)
}

/// 只有一片的是第幾片；好幾片的照每一首自己的。
fn single(discs: &BTreeSet<i64>) -> Option<i64> {
    discs.first().copied().filter(|_| discs.len() == 1)
}

/// 照寫的第幾片。有兩張是同一片，或兩處說的不同，就是看不出來。
fn numbers(list: &Rows) -> Option<Nos> {
    let mut seen = BTreeSet::new();
    list.iter().map(|(_, a)| {
        let mine = a.clue.written().ok()?;
        let no = single(&mine);
        mine.into_iter().all(|d| seen.insert(d)).then_some(no)
    }).collect()
}

/// 都沒寫第幾片，但品番一號接一號。分開賣的品番也常相連，所以要寫明專輯演出者，資料夾名稱除了品番也要相同。
/// 兩種盤的大多數歌相同，重複的不到一成才算不同片。四片以上可以缺一兩片：暫時不見的時候，其他的還是同一套。
fn in_a_row(list: &Rows, codes: &[(String, i64)]) -> Option<Nos> {
    let low = codes.iter().map(|c| c.1).min()?;
    let all: BTreeSet<i64> = codes.iter().map(|c| c.1).collect();
    let (n, span) = (list.len() as i64, all.last()? - low + 1);
    let row = codes.iter().all(|c| c.0 == codes[0].0) && all.len() == list.len() && (span - n) * 4 <= n;
    let blank = |a: &Album| a.clue.by && a.clue.discs() == BTreeSet::from([1]) && a.clue.said() == Ok(None) && stem(a.clue.folder()) == stem(list[0].1.clue.folder());
    if !row || !list.iter().all(|x| blank(x.1)) {
        return None;
    }
    let mut songs: HashMap<String, usize> = HashMap::new();
    for (_, a) in list {
        a.tracks.iter().map(|t| t.bare()).collect::<HashSet<_>>().into_iter().for_each(|k| *songs.entry(k).or_default() += 1);
    }
    let twice: usize = songs.iter().filter(|(k, n)| k.is_empty() || **n > 1).map(|x| x.1).sum();
    // 歌名的寫法不同、長度卻一路相同的，是同一張的兩種盤
    let same = |a: &Album, b: &Album| {
        let hits = a.tracks.iter().zip(&b.tracks).filter(|(x, y)| x.dur > 0.0 && (x.dur - y.dur).abs() < 1.5).count();
        hits > 1 && hits * 2 >= a.tracks.len().min(b.tracks.len())
    };
    let fresh = twice * 10 < songs.values().sum() && !list.iter().enumerate().any(|(i, x)| list[..i].iter().any(|y| same(x.1, y.1)));
    fresh.then(|| codes.iter().map(|c| Some(c.1 - low + 1)).collect())
}

/// 使用者說是同一套的。寫了第幾片的照寫的，其他的照品番，沒有品番就照資料夾名稱；本編補在空著的號碼，特典接在最後。
/// 品番一號接一號、沒有缺的，順序就是品番的，特典也不移。
fn arrange(list: &Rows) -> Nos {
    if let Some(n) = numbers(list) {
        return n;
    }
    let codes: Option<Vec<_>> = list.iter().map(|x| x.1.clue.code()).collect();
    let row = codes.as_ref().is_some_and(|c| {
        let all: BTreeSet<_> = c.iter().collect();
        all.len() == c.len() && all.iter().zip(all.iter().skip(1)).all(|(a, b)| a.0 == b.0 && a.1 + 1 == b.1)
    });
    let of = |i: usize| (!row && bonus(list[i].1), codes.as_ref().map(|c| &c[i]));
    let mut order: Vec<usize> = (0..list.len()).collect();
    order.sort_by(|x, y| of(*x).cmp(&of(*y)).then_with(|| natural(&list[*x].1.clue.dir, &list[*y].1.clue.dir)));
    let (mut out, mut used, mut left) = (vec![None; list.len()], BTreeSet::new(), Vec::new());
    for i in order {
        match list[i].1.clue.sure().filter(|d| d.is_disjoint(&used)) {
            Some(d) => { out[i] = single(&d); used.extend(d); }
            None => left.push(i),
        }
    }
    for i in left {
        let n = if of(i).0 { used.last().map_or(1, |n| n + 1) } else { (1..).find(|n| !used.contains(n)).unwrap_or(1) };
        used.insert(n);
        out[i] = Some(n);
    }
    out
}

fn bonus(a: &Album) -> bool {
    [a.clue.folder(), &a.clue.raw, &a.title].into_iter().any(|t| extra(t).is_some())
}

// ---------- 每一片的名字 ----------

/// 名稱裡說是特典的那幾個字，例如「特典CD」。「特典CD付」說的是整張附了什麼，不算。
pub(crate) fn extra(text: &str) -> Option<String> {
    static EXTRA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[^\s\[\]()【】「」『』/_-]*(?:特典|ボーナス)(?:\s?(?:cd|disc|disk|ディスク))?[^\s\[\]()【】「」『』/_-]*|\bbonus[\s-]?(?:cd|disc|disk)\b").expect("內建的規則"));
    let t: String = text.nfkc().collect();
    EXTRA.find_iter(&t).map(|m| trim(m.as_str())).find(|s| !s.contains('付') && s.chars().count() <= 24)
}

/// 「Disc 3」後面的字當成這一片的名字；只有格式、品番，或就是專輯名稱的不算。
fn own(text: &str, title: &str) -> Option<String> {
    static TECH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:flac|wav|wave|alac|ape|tak|tta|mp3|aac|m4a|dsf|dff|dsd\d*|wv|iso|cue|log|bk|scans?|hi-?res|eac|web|cd|dvd|bd|rip|kbps|k?hz|bits?|of|\d+(?:k|khz|bit|kbps)?)$").expect("內建的規則"));
    let after = mark(text)?.2;
    let s = CODE.replace_all(&plain(&after).0, " ").into_owned();
    let s = trim(&s);
    let words = s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).any(|w| !TECH.is_match(w));
    (words && !letters(title).contains(&letters(&s))).then_some(s)
}

/// 版本分頁的名稱都一樣時用來分的：是什麼特典、是第幾片、寫在資料夾上的品番。
pub(crate) fn hint(db: &Connection, id: i64, folder: &str, title: &str) -> Result<(Option<String>, Option<i64>, Option<String>)> {
    let raw: Option<String> = db.prepare_cached("SELECT CASE WHEN json_valid(f.tags) THEN f.tags->>'$.album' END FROM tracks t JOIN files f ON f.id=t.id WHERE t.album_id=? ORDER BY t.id LIMIT 1").map_err(err)?.query_row([id], |r| r.get(0)).optional().map_err(err)?.flatten();
    let songs = db.prepare_cached("SELECT COALESCE(disc,1),COUNT(*) FROM tracks WHERE album_id=? GROUP BY 1").map_err(err)?.query_map([id], |r| Ok((r.get(0)?, r.get(1)?))).and_then(Iterator::collect).map_err(err)?;
    let mut clue = Clue { dir: folder.into(), raw: raw.unwrap_or_default(), songs, ..Clue::default() };
    if clue.few() {
        clue.blank = blank(db, id).map_err(err)?;
    }
    let bonus = [folder, &clue.raw, title].into_iter().find_map(extra);
    Ok((bonus, clue.said().ok().flatten().or_else(|| single(&clue.discs())), code(folder).map(|(a, n)| format!("{a}-{n}"))))
}

/// 使用者自己取的片名，在 `lb_edit` 裡是那一片所在專輯的 `part:1`；數字是那張專輯裡的第幾片，不是畫面上的，整套重排時不會換到別片。
pub(crate) const PART: &str = "part:";

/// 這個欄位是哪一片的名字。
pub(crate) fn part(field: &str) -> Option<i64> {
    field.strip_prefix(PART)?.parse().ok().filter(|n: &i64| (0..10_000).contains(n) && field.len() == PART.len() + n.to_string().len())
}

/// 一片裡，標籤與資料夾寫法相同的那幾首。
struct Hand {
    album: i64,
    /// 在那張專輯裡是第幾片
    disc: i64,
    title: String,
    /// 可能寫著名字的：專輯標籤、專輯名稱、資料夾
    texts: [String; 3],
    n: i64,
}

/// 一張專輯（`whole` 的結果）的每一片：第幾片、自己的名字。只有一片時是空的。
/// 第二份是改名字用的：存在哪張專輯的哪個欄位、檔案寫的名字、有沒有改過。
///
/// 名字是那一片的歌自己的標籤與資料夾寫的，跟著歌走；寫的號碼和顯示的不同時不會因此換到別片，檔案兩處寫的不同時也看不出誰對。
pub(crate) fn names(db: &Connection, ids: &[i64]) -> Result<(Vec<Value>, Vec<Value>)> {
    let title: String = db.query_row(&format!("SELECT {} FROM albums a WHERE a.id=?", lib::TITLE), [ids[0]], |r| r.get(0)).optional().map_err(err)?.unwrap_or_default();
    let mut q = db.prepare_cached("SELECT COALESCE(s.no,t.disc,1),t.album_id,COALESCE(t.disc,1),t.path,a.title,CASE WHEN json_valid(f.tags) THEN f.tags->>'$.album' END
        FROM tracks t JOIN albums a ON a.id=t.album_id JOIN files f ON f.id=t.id LEFT JOIN lb_disc s ON s.album_id=t.album_id WHERE t.album_id IN (SELECT value FROM json_each(?)) ORDER BY t.id").map_err(err)?;
    let rows = q.query_map([json!(ids).to_string()], |r| {
        let path: String = r.get(3)?;
        let dir = Path::new(crate::cue::real(&path)).parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let title: String = r.get(4)?;
        Ok((r.get::<_, i64>(0)?, Hand { album: r.get(1)?, disc: r.get(2)?, texts: [r.get::<_, Option<String>>(5)?.unwrap_or_default(), title.clone(), dir], title, n: 1 }))
    }).map_err(err)?;
    let mut all: BTreeMap<i64, Vec<Hand>> = BTreeMap::new();
    for r in rows {
        let (no, x) = r.map_err(err)?;
        let list = all.entry(no).or_default();
        match list.iter_mut().find(|y| (y.album, y.disc, &y.texts) == (x.album, x.disc, &x.texts)) {
            Some(y) => y.n += 1,
            None => list.push(x),
        }
    }
    if all.len() < 2 {
        return Ok(Default::default());
    }
    // 混進別片的幾首時看大多數的，不是最早掃描到的那一首；一樣多才看先後
    let all: Vec<(i64, Hand)> = all.into_iter().filter_map(|(no, l)| Some((no, l.into_iter().min_by_key(|x| Reverse(x.n))?))).collect();
    let mut out = Vec::new();
    for (i, (no, x)) in all.iter().enumerate() {
        // 好幾片共用同一段文字時，寫著第幾片的只算那一片的
        let ours = |t: &&String| mark(t).is_none_or(|m| m.1 == *no) || !all.iter().enumerate().any(|(j, y)| j != i && y.1.texts.contains(t));
        let texts: Vec<&String> = x.texts.iter().filter(ours).collect();
        let more = || x.title.strip_prefix(&title).filter(|m| mark(m).is_none()).map(trim).filter(|m| !letters(m).is_empty());
        out.push(texts.iter().find_map(|t| own(t, &title)).or_else(|| texts.iter().find_map(|t| extra(t))).or_else(more));
    }
    // 每一片都一樣的，說的是整套
    let same = out.iter().all(|x| *x == out[0]);
    let mut given = db.prepare_cached("SELECT e.value->>'$' FROM albums a JOIN lb_edit e ON e.kind='album' AND e.key=a.key WHERE a.id=? AND e.field=? AND json_valid(e.value)").map_err(err)?;
    let (mut discs, mut parts) = (Vec::new(), Vec::new());
    for ((no, x), name) in all.iter().zip(out) {
        let (file, field) = (name.filter(|_| !same), format!("{PART}{}", x.disc));
        let mine: Option<String> = given.query_row(params![x.album, field], |r| r.get(0)).optional().map_err(err)?.flatten();
        discs.push(json!({"no": no, "name": mine.as_ref().or(file.as_ref())}));
        parts.push(json!({"no": no, "id": x.album, "field": field, "original": file, "edited": mine.is_some()}));
    }
    Ok((discs, parts))
}

// ---------- 查詢 ----------

/// 這張專輯連同同一套的各片，第一片在前；不是多片套裝時只有自己。
pub fn whole(db: &Connection, id: i64) -> Result<Vec<i64>> {
    let l = lib::ids(db, "SELECT album_id FROM lb_disc WHERE main=(SELECT main FROM lb_disc WHERE album_id=?) ORDER BY pos", vec![id.into()])?;
    Ok(if l.is_empty() { vec![id] } else { l })
}

/// 同 `whole`，一次好幾張；重複的只留第一個。
pub fn every(db: &Connection, ids: &[i64]) -> Result<Vec<i64>> {
    let sets = sets(db)?;
    let home: HashMap<i64, &Vec<i64>> = sets.values().flat_map(|l| l.iter().map(move |i| (*i, l))).collect();
    let mut seen = HashSet::new();
    let each = ids.iter().flat_map(|i| home.get(i).map_or(std::slice::from_ref(i), |l| l.as_slice()));
    Ok(each.copied().filter(|i| seen.insert(*i)).collect())
}

/// 每一套：代表整套的那一片（第一片） → 每一片。
pub fn sets(db: &Connection) -> Result<BTreeMap<i64, Vec<i64>>> {
    let mut q = db.prepare_cached("SELECT main,album_id FROM lb_disc ORDER BY main,pos").map_err(err)?;
    let mut out: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for r in q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)? {
        let (main, id) = r.map_err(err)?;
        out.entry(main).or_default().push(id);
    }
    Ok(out)
}

/// 套裝裡的每一片 → 代表整套的那一片。
pub fn homes(db: &Connection) -> Result<HashMap<i64, i64>> {
    Ok(sets(db)?.into_iter().flat_map(|(main, l)| l.into_iter().map(move |id| (id, main))).collect())
}

/// 匯出：使用者自己排成多片（`one`）或拆開（`apart`）的，一套一筆。
pub fn export(db: &Connection) -> Result<crate::export::Exported> {
    let mut all: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    // 還沒用新版開過的資料庫沒有這張表
    if db.table_exists(None, "lb_box").map_err(err)? {
        for mut r in lib::rows(db, "SELECT b.box,b.key,a.title,a.artist,a.folder FROM lb_box b LEFT JOIN albums a ON a.key=b.key ORDER BY b.box,b.key", vec![])? {
            let name = r.as_object_mut().and_then(|m| m.remove("box")).and_then(|b| b.as_str().map(str::to_string)).unwrap_or_default();
            all.entry(name).or_default().push(r);
        }
    }
    Ok(crate::export::Exported::Json(all.into_iter().map(|(name, l)| json!({"choice": if name.starts_with(OFF) { "apart" } else { "one" }, "discs": l})).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disc_numbers_in_names() {
        for (text, want) in [("套裝 CD1", Some(("套裝", 1, ""))), ("[LACA-39502] 套裝 [Disc 3] [WAV]", Some(("[LACA-39502] 套裝", 3, "WAV"))), ("套裝 (Disc 3: 特典CD)", Some(("套裝", 3, "特典CD"))),
            ("Disc 2", Some(("", 2, ""))), ("套裝　ＤＩＳＣ０３", Some(("套裝", 3, ""))), ("套裝 Disc 1/12", Some(("套裝", 1, ""))), ("套裝 ディスク2", Some(("套裝", 2, ""))), ("套裝 第3枚", Some(("套裝", 3, ""))), ("第2片", Some(("", 2, ""))), ("套裝 2枚目", Some(("套裝", 2, ""))),
            ("ORIGINAL SOUNDTRACK CD2", Some(("ORIGINAL SOUNDTRACK", 2, ""))), ("[CD 16-44] 套裝 Disc 2", Some(("[CD 16-44] 套裝", 2, ""))), ("[Blu-spec CD2] 套裝 Disc 1", Some(("[Blu-spec CD2] 套裝", 1, ""))),
            ("套裝 光碟3", Some(("套裝", 3, ""))), ("第一片", Some(("", 1, ""))), ("套裝 第十二枚", Some(("套裝", 12, ""))), ("套裝 二十三枚目 特典", Some(("套裝", 23, "特典"))),
            // 集數、格式、別的字
            ("ドラマCD 2", None), ("ドラマ CD2", None), ("Character Song CD 3", None), ("套裝 [CD 16-44.1]", None), ("套裝 [CD 16/44]", None), ("CD 320kbps", None), ("COMPLETE CD-BOX", None), ("2CD", None), ("ACDC 12", None), ("CD 2017", None), ("Discovery 3", None), ("套裝 2枚組", None), ("套裝 [CD2枚組]", None), ("套裝 CD2枚", None), ("套裝 CD2枚目", Some(("套裝", 2, ""))),
            ("套裝 [Blu-spec CD2]", None), ("套裝 SHM-CD2", None), ("套裝 [HQ-CD 2]", None), ("UHQCD2", None), ("套裝 Special CD 2", None), ("VOICE CD2", None), ("套裝 朗読CD2", None), ("第二張專輯", None), ("第2張單曲", None), ("一片雪花", None),
            // 後面直接接著字的是另一張
            ("我的第一張精選輯", None), ("第二張國語專輯", None), ("海 第一張EP", None), ("甲の一枚目アルバム", None), ("海 第1枚アルバム", None), ("海的第一片天空", None), ("甲 1枚目のシングル", None), ("海 CD2枚目アルバム", None), ("海 朗読 CD2", None),
            ("套裝 第3枚目", Some(("套裝", 3, ""))), ("套裝 第1枚【特典】", Some(("套裝", 1, "特典"))), ("套裝 CD3特典", Some(("套裝", 3, "特典")))] {
            assert_eq!(mark(text), want.map(|(a, n, b): (&str, i64, &str)| (a.to_string(), n, b.to_string())), "{text}");
        }
    }

    /// 資料夾寫的要和專輯標籤一起看。
    #[test]
    fn disc_numbers_of_folders() {
        for (folder, raw, want) in [("海CD1", "海", Ok(Some(1))), ("[LACA-39500] 海DISC02 [WAV]", "海", Ok(Some(2))), ("海ディスク3", "海", Ok(Some(3))), ("VOICE CD2", "VOICE", Ok(Some(2))), ("海朗読CD1", "海朗読CD1", Ok(None)), ("海CD1", "空", Ok(None)), ("海CD1", "", Ok(None)),
            ("海 [CD1-2]", "海", Ok(None)), ("海HQCD2", "海", Ok(None)), ("02", "海", Ok(Some(2))), ("海 CD1", "海 Disc 2", Err(())), ("丙", "海 Disc 2", Ok(Some(2)))] {
            assert_eq!(told(folder, raw), want, "{folder}／{raw}");
        }
    }

    #[test]
    fn the_name_of_the_whole_set() {
        for (title, want) in [("ホシ！　Disc 1 本編", "ホシ！"), ("【ホシ】 (Disc 2: 特典)", "【ホシ】"), ("Disc 1", "Disc 1"), ("ホシ！", "ホシ！"), ("ホシ ドラマCD 1", "ホシ ドラマCD 1")] {
            assert_eq!(whole_name(title), want);
        }
    }

    #[test]
    fn catalogue_numbers() {
        for (text, want) in [("LACA-39500", Some(("LACA", "39500"))), ("[LACA-39500] 套裝 [WAV]", Some(("LACA", "39500"))), ("ＬＡＣＡ－３９５００", Some(("LACA", "39500"))), ("[KMCM-0012] 套裝", Some(("KMCM", "0012"))), ("LACA-39500~39511", None), ("LACA-39500, LACA-39501", None),
            ("套裝 Vol-001", None), ("VOL-001", None), ("套裝", None), ("[FLAC-24961]", None)] {
            assert_eq!(code(text), want.map(|(a, n): (&str, &str)| (a.to_string(), n.to_string())), "{text}");
        }
    }

    #[test]
    fn discs_with_their_own_names() {
        for (text, want) in [("套裝 Disc 3 特典CD", Some("特典CD")), ("套裝 [Disc 3 特典CD] [WAV]", Some("特典CD")), ("套裝 Disc 3「特典CD」", Some("特典CD")), ("CD2 - Instrumental", Some("Instrumental")), ("Disc 1 本編", Some("本編")),
            ("套裝 CD3", None), ("CD3 [WAV]", None), ("CD3 [WAV+CUE]", None), ("CD3 [FLAC 24bit-96kHz]", None), ("CD3 [LACA-39502]", None), ("Disc 3 套裝", None), ("套裝", None)] {
            assert_eq!(own(text, "套裝").as_deref(), want, "{text}");
        }
        for (text, want) in [("套裝 特典CD", Some("特典CD")), ("特典CD", Some("特典CD")), ("套裝 [ゲーマーズ特典CD]", Some("ゲーマーズ特典CD")), ("套裝 Bonus CD", Some("Bonus CD")), ("套裝 (特典CD付)", None), ("套裝", None), ("Bonus Track 收錄", None)] {
            assert_eq!(extra(text).as_deref(), want, "{text}");
        }
    }
}
