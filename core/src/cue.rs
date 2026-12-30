//! 整軌加 CUE：一個音檔分成好幾首。音檔與 CUE 都只讀不寫。
//!
//! 分出來的每一首在 `files` 裡是一列，路徑是「音檔的路徑|曲號」（`|` 不能用在 Windows 的檔名），
//! 所以最愛、播放紀錄、更正、播放清單、搬家都和一般的歌一樣處理。要打開檔案時先經過 [`real`]。
//! 起訖時間在 tag 的 `cue`，單位是 1/75 秒，沒有結尾的一直播到檔案結束。
//!
//! CUE 不可信：大小、曲數、文字長度都有上限；只用檔名去找同一個資料夾裡的音檔，不照裡面的路徑開檔；
//! 時間對不上音檔長度的整份不用，照原本的一個檔案顯示。
use crate::charset;
use crate::library::{load_tags, Result};
use crate::tags;
use crate::text::{norm, round2};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, MAIN_SEPARATOR};

const MAX: u64 = 256 << 10;
const FRAMES: i64 = 75;

/// 每個音檔分成的歌：曲號與 tag。空的表示這個檔案不要列出來（已經有分好的檔案）。
pub type Cuts = BTreeMap<String, Vec<(i64, Value)>>;

fn split(path: &str) -> Option<(&str, &str)> {
    path.rsplit_once('|').filter(|(p, n)| (n.len() == 2 || n.len() == 3 && !n.starts_with('0') && crate::sacd::is_iso(p)) && n.bytes().all(|b| b.is_ascii_digit()) && tags::is_audio(p))
}

/// 真正的檔案；一般的路徑原樣傳回。
pub fn real(path: &str) -> &str {
    split(path).map_or(path, |x| x.0)
}

pub fn is_part(path: &str) -> bool {
    split(path).is_some()
}

pub fn part(path: &str, n: i64) -> String {
    format!("{path}|{n:02}")
}

pub fn is_cue(name: &str) -> bool {
    tags::ext(name) == "cue"
}

/// tag 裡的起點與終點（秒）。
pub fn range(t: &Map<String, Value>) -> Option<(f64, Option<f64>)> {
    let c = t.get("cue")?.as_array()?;
    let sec = |v: &Value| v.as_i64().filter(|n| (0..100 * 3600 * FRAMES).contains(n)).map(|n| n as f64 / FRAMES as f64);
    let (a, b) = (sec(c.first()?)?, c.get(1).and_then(sec));
    b.is_none_or(|b| b > a).then_some((a, b))
}

/// 這一首在音檔裡的起訖；一般的歌是 None。
pub fn of(db: &Connection, path: &str) -> Result<Option<(f64, Option<f64>)>> {
    if !is_part(path) {
        return Ok(None);
    }
    let t: Option<Option<String>> = db.prepare_cached("SELECT tags FROM files WHERE path=?").and_then(|mut q| q.query_row([path], |r| r.get(0)).optional()).map_err(|e| e.to_string())?;
    Ok(range(&load_tags(&t.flatten().unwrap_or_default())))
}

// ---------- 文字 ----------

/// 舊的 CUE 沒有寫編碼。檔名對得上的那一種優先，都對得上或都對不上時選最像的。
fn decode(b: &[u8], known: &dyn Fn(&str) -> bool) -> String {
    let mut all = charset::read(b);
    let hit = all.iter().position(|t| Sheet::parse(t).is_some_and(|s| s.files.iter().any(|f| known(&f.name)))).unwrap_or(0);
    all.swap_remove(hit)
}

/// 以前分好的結果，編碼會不會是認錯的：把字倒回原本的位元組，用現在的方法再解一次會不一樣。
/// 全是英文的也算：那時讀不通的字直接拿掉，「André」只剩「Andr」，要看 CUE 才知道。
pub(crate) fn doubt(cuts: &Cuts) -> bool {
    use encoding_rs::{GBK, SHIFT_JIS};
    if cuts.values().all(Vec::is_empty) {
        return false;
    }
    let songs = cuts.values().flatten().flat_map(|x| ["title", "artist", "composer", "albumartist", "album", "genre"].map(|k| &x.1[k]));
    let text: Vec<&str> = songs.flat_map(|v| v.as_array().map_or(vec![v], |l| l.iter().collect())).filter_map(Value::as_str).filter(|t| !t.is_ascii()).collect();
    // 歌名裡不會有使用者自訂的字；整張沒有一個假名的，倒回去少了字也看不出來（「Così」只剩「Cos」）
    if !text.iter().any(|t| t.contains(|c| matches!(c, 'ぁ'..='ヿ'))) || text.iter().any(|t| t.contains(|c| matches!(c, '\u{e000}'..='\u{f8ff}'))) {
        return true;
    }
    // 那時先試 Shift_JIS，接著是幾乎什麼都解得開的 GBK
    let e = if text.iter().all(|t| !SHIFT_JIS.encode(t).2) { SHIFT_JIS } else { GBK };
    let text = text.into_iter().filter(|t| !e.encode(t).2).collect::<Vec<_>>().join("\n");
    charset::read(&e.encode(&text).0).swap_remove(0) != text
}

/// 指令後面的文字：有引號取引號裡的，否則取整段。
fn value(s: &str) -> String {
    let s = s.trim();
    let t = s.strip_prefix('"').map_or(s, |r| r.rfind('"').map_or(r, |i| &r[..i]));
    t.chars().filter(|c| !c.is_control() && *c != '\u{fffd}').take(500).collect::<String>().trim().to_string()
}

/// `分:秒:格`。
fn time(s: &str) -> Option<i64> {
    let v: Vec<i64> = s.trim().split(':').map(|x| x.parse().ok().filter(|n| (0..6000).contains(n))).collect::<Option<_>>()?;
    match v[..] {
        [m, s, f] if s < 60 && f < FRAMES => Some((m * 60 + s) * FRAMES + f),
        _ => None,
    }
}

#[derive(Default, Debug)]
struct Song {
    n: i64,
    audio: bool,
    title: String,
    artist: String,
    writer: String,
    start: i64,
}

#[derive(Default, Debug)]
struct Disc {
    name: String,
    songs: Vec<Song>,
}

#[derive(Default, Debug)]
struct Sheet {
    title: String,
    artist: String,
    date: String,
    genre: String,
    disc: Option<i64>,
    files: Vec<Disc>,
}

impl Sheet {
    /// 看不懂的行略過；曲號重複或太多就整份不用。
    fn parse(text: &str) -> Option<Self> {
        Self::read(text).filter(|s| s.files.iter().any(|f| !f.songs.is_empty()))
    }

    fn read(text: &str) -> Option<Self> {
        let mut s = Self::default();
        let mut now: Option<Song> = None;
        let mut all = 0;
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            match (word.to_ascii_uppercase().as_str(), &mut now) {
                ("FILE", _) => {
                    // 最後一個字是格式
                    let rest = rest.trim();
                    let name = if rest.starts_with('"') { value(rest) } else { value(rest.rsplit_once(char::is_whitespace).map_or(rest, |x| x.0)) };
                    s.files.push(Disc { name, songs: Vec::new() });
                    if s.files.len() > 99 {
                        return None;
                    }
                }
                ("TRACK", _) => {
                    let mut w = rest.split_whitespace();
                    let n = w.next()?.parse().ok().filter(|n| (1..100).contains(n))?;
                    now = Some(Song { n, audio: w.next().is_none_or(|k| k.eq_ignore_ascii_case("audio")), ..Default::default() });
                }
                ("TITLE", Some(t)) => t.title = value(rest),
                ("TITLE", None) => s.title = value(rest),
                ("PERFORMER", Some(t)) => t.artist = value(rest),
                ("PERFORMER", None) => s.artist = value(rest),
                ("SONGWRITER", Some(t)) => t.writer = value(rest),
                // 曲子算在 INDEX 01 所在的檔案；它的前奏（INDEX 00）可以在前一個檔案
                ("INDEX", Some(t)) => if let Some(at) = rest.trim().strip_prefix("01").filter(|r| r.starts_with(char::is_whitespace)) {
                    t.start = time(at)?;
                    let (n, file) = (t.n, s.files.last_mut()?);
                    file.songs.push(std::mem::take(t));
                    // 之後的 TITLE 等等不該再出現，留一個丟棄用的
                    all += 1;
                    if all > 99 || s.files.iter().flat_map(|f| &f.songs).filter(|x| x.n == n).count() > 1 {
                        return None;
                    }
                },
                ("REM", _) => {
                    let (k, v) = rest.trim().split_once(char::is_whitespace).unwrap_or_default();
                    match k.to_ascii_uppercase().as_str() {
                        "DATE" => s.date = value(v),
                        "GENRE" => s.genre = value(v),
                        "DISCNUMBER" => s.disc = value(v).parse().ok().filter(|n| (1..1000).contains(n)),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Some(s)
    }
}

// ---------- 配上音檔 ----------

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |x| x.0)
}

fn last(name: &str) -> &str {
    name.rsplit(['\\', '/']).next().unwrap_or(name)
}

/// 副檔名是後來才認得的（`tags::newer`）。旁邊多認出一個這種檔案時，原本分好的整軌要一模一樣，最愛與紀錄才接得上。
fn late(name: &str) -> bool {
    tags::newer(&tags::ext(name))
}

/// 資料夾裡的音檔，檔名只整理一次。後來才認得的排在後面。
struct Names<'a>(Vec<(&'a String, String, String)>);

impl<'a> Names<'a> {
    fn new(audio: &'a [String]) -> Self {
        let mut all: Vec<_> = audio.iter().map(|a| (a, norm(a), norm(stem(a)))).collect();
        all.sort_by_key(|a| late(a.0));
        Self(all)
    }

    /// 資料夾裡唯一的音檔；先只數原本就認得的。
    fn single(&self) -> Option<&(&'a String, String, String)> {
        let old = self.0.iter().filter(|a| !late(a.0)).count();
        self.0.first().filter(|_| old == 1 || self.0.len() == 1)
    }

    /// CUE 說的檔案是哪一個。檔名常常和實際不符：轉過檔的副檔名不同，或整個改過名。
    fn find(&self, want: &str, only: bool, own: &str) -> Option<&'a String> {
        let want = norm(last(want));
        let same = |n: &str| {
            let n = norm(n);
            self.0.iter().find(|a| a.2 == n)
        };
        let exact = |new: bool| self.0.iter().find(|a| a.1 == want && late(a.0) == new);
        exact(false)
            .or_else(|| same(stem(&want)).filter(|a| !late(a.0)))
            .or_else(|| exact(true))
            .or_else(|| same(stem(&want)))
            // 只有一個檔案的 CUE：和 CUE 同名的，或資料夾裡唯一的音檔
            .or_else(|| only.then(|| same(own).or_else(|| same(stem(own))).or_else(|| self.single())).flatten())
            .map(|a| a.0)
    }
}

/// 每一首的 tag：以音檔本身的為底，換上 CUE 寫的。時間不合理時回傳 None。
fn songs(s: &Sheet, d: &Disc, t: &Map<String, Value>) -> Option<Vec<(i64, Value)>> {
    let dur = t.get("dur").and_then(Value::as_f64).filter(|_| t.get("ok") == Some(&json!(true)))?;
    let good = d.songs.len() > 1 && d.songs.windows(2).all(|w| w[0].start < w[1].start && w[0].n < w[1].n)
        && (d.songs.last()?.start as f64 / FRAMES as f64) < dur - 0.5;
    if !good {
        return None;
    }
    let has = |k: &str| t.get(k).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
    let year = |v: &str| v.split(|c: char| !c.is_ascii_digit()).find(|x| x.len() == 4 && (x.starts_with("19") || x.starts_with("20"))).and_then(|x| x.parse::<i64>().ok());
    let mut out = Vec::new();
    for (i, x) in d.songs.iter().enumerate().filter(|x| x.1.audio) {
        let mut m = t.clone();
        // 這些說的是整個檔案，不是其中一首
        for k in ["isrc", "mb_track", "composer", "lyricist", "arranger"] {
            m.remove(k);
        }
        let end = d.songs.get(i + 1).map(|n| n.start);
        let from = x.start as f64 / FRAMES as f64;
        m.insert("title".into(), json!(if x.title.is_empty() { format!("Track {:02}", x.n) } else { x.title.clone() }));
        m.insert("track".into(), json!(x.n));
        m.insert("dur".into(), json!(round2(end.map_or(dur, |e| e as f64 / FRAMES as f64) - from)));
        m.insert("cue".into(), json!([x.start, end]));
        if let Some(a) = [&x.artist, &s.artist].into_iter().find(|a| !a.is_empty()) {
            m.insert("artist".into(), json!([a]));
        }
        if !x.writer.is_empty() {
            m.insert("composer".into(), json!([x.writer]));
        }
        if !t.contains_key("albumartist") && !s.artist.is_empty() {
            m.insert("albumartist".into(), json!([s.artist]));
        }
        for (k, v) in [("album", &s.title), ("genre", &s.genre)] {
            if !has(k) && !v.is_empty() {
                m.insert(k.into(), json!(v));
            }
        }
        if t.get("year").is_none_or(Value::is_null) {
            m.insert("year".into(), json!(year(&s.date)));
        }
        if let Some(n) = s.disc.filter(|_| t.get("disc").is_none_or(Value::is_null)) {
            m.insert("disc".into(), json!(n));
        }
        out.push((x.n, Value::Object(m)));
    }
    (out.len() > 1).then_some(out)
}

pub(crate) fn bytes(path: &Path) -> Option<Vec<u8>> {
    let mut b = Vec::new();
    fs::File::open(path).ok()?.take(MAX + 1).read_to_end(&mut b).ok()?;
    (b.len() as u64 <= MAX).then_some(b)
}

type Tags = Map<String, Value>;

fn length(t: &Tags) -> f64 {
    t.get("dur").and_then(Value::as_f64).unwrap_or(0.0)
}

/// 這些歌在別的檔案裡是不是都有。只有長度相近不算，還要曲名對得上；曲名不同時，要三首以上、曲號與長度都吻合。
/// 回傳對到的檔案。沒把握就當成沒有，兩邊都列出來。`whole` 是整軌的檔名。
fn split_already(whole: &str, list: &[(i64, Value)], rest: &[(String, Tags)], used: &[bool]) -> Option<Vec<usize>> {
    // 後來才認得的分軌不能取代原本就分好的整軌；有版權鎖、放不出來的也不算，不然聽得到的那份反而不見
    let fine: Vec<bool> = rest.iter().map(|r| !late(&r.0) || late(whole) && r.1.get("ok") == Some(&json!(true))).collect();
    let title = |t: &Value| norm(t.as_str().unwrap_or_default());
    let names: Vec<String> = rest.iter().map(|r| r.1.get("title").map(&title).unwrap_or_default()).collect();
    let (mut mine, mut named, mut exact) = (Vec::new(), 0, true);
    for (n, t) in list {
        let (d, name) = (t["dur"].as_f64().unwrap_or(0.0), title(&t["title"]));
        // 分軌時前奏可能留在前一首或去掉，容許差一點
        let off = |i: usize| (length(&rest[i].1) - d).abs();
        let called = |i: usize| !name.is_empty() && names[i] == name;
        let numbered = |i: usize| rest[i].1.get("track").and_then(Value::as_i64) == Some(*n);
        let i = (0..rest.len()).filter(|i| fine[*i] && !used[*i] && !mine.contains(i) && off(*i) <= 3.0 && (called(*i) || numbered(*i)))
            .min_by(|a, b| (!called(*a), !numbered(*a)).cmp(&(!called(*b), !numbered(*b))).then(off(*a).total_cmp(&off(*b))))?;
        named += called(i) as usize;
        exact &= numbered(i) && off(i) <= 1.0;
        mine.push(i);
    }
    (named * 2 > list.len() || exact && list.len() >= 3).then_some(mine)
}

/// 一個資料夾裡的 CUE 怎麼分。
#[derive(Default)]
pub struct Plan {
    pub cuts: Cuts,
    /// 有看不懂的 CUE
    pub odd: bool,
    /// 讀不出內容的音檔
    pub bad: HashSet<String>,
}

/// 一個資料夾裡的整軌各分成哪些歌。`audio`、`cues` 是檔名；`info` 給出音檔的 tag。
pub fn cuts(dir: &str, audio: &[String], cues: &[String], info: &dyn Fn(&str) -> Tags) -> Plan {
    let at = |n: &str| format!("{}{MAIN_SEPARATOR}{n}", dir.trim_end_matches(MAIN_SEPARATOR));
    let mut read: HashMap<String, Tags> = HashMap::new();
    let mut info = |n: &String| read.entry(n.clone()).or_insert_with(|| info(&at(n))).clone();
    let names = Names::new(audio);
    let mut plan = Plan::default();
    // 和音檔同名的 CUE 優先
    let mut cues: Vec<(bool, &String)> = cues.iter().map(|c| {
        let n = norm(stem(c));
        (!names.0.iter().any(|a| a.1 == n || a.2 == n), c)
    }).collect();
    cues.sort();
    for (_, c) in cues {
        let sheet = bytes(Path::new(&at(c))).map(|b| decode(&b, &|n| names.find(n, false, "").is_some())).and_then(|t| Sheet::parse(&t));
        let Some(s) = sheet else { plan.odd = true; continue };
        let only = s.files.iter().filter(|f| !f.songs.is_empty()).count() == 1;
        for d in s.files.iter().filter(|d| d.songs.len() > 1) {
            let Some(a) = names.find(&d.name, only, stem(c)).filter(|a| !plan.cuts.contains_key(*a)) else { continue };
            let t = info(a);
            if t.get("ok") != Some(&json!(true)) {
                plan.bad.insert(a.clone());
            }
            if let Some(v) = songs(&s, d, &t) {
                plan.cuts.insert(a.clone(), v);
            }
        }
    }
    let out = &mut plan.cuts;
    if out.is_empty() {
        return plan;
    }
    // 同一份內容不能出現兩次。已經有分好的檔案就用那些，原本的最愛與紀錄都在上面
    let rest: Vec<(String, Tags)> = audio.iter().filter(|a| !out.contains_key(*a)).map(|a| (a.clone(), info(a))).collect();
    let mut used = vec![false; rest.len()];
    for (whole, list) in out.iter_mut() {
        if let Some(mine) = split_already(whole, list, &rest, &used) {
            mine.into_iter().for_each(|i| used[i] = true);
            list.clear();
        }
    }
    // 同名、同長度、不同格式的整軌只留一份
    let whole: Vec<(String, f64)> = out.iter().filter(|x| !x.1.is_empty()).map(|x| (x.0.clone(), length(&info(x.0)))).collect();
    let rest: Vec<(String, f64)> = rest.iter().enumerate().filter(|r| !used[r.0]).map(|(_, r)| (r.0.clone(), length(&r.1))).collect();
    let mut kept: Vec<&(String, f64)> = Vec::new();
    for x in whole.iter().chain(&rest) {
        if kept.iter().any(|k| norm(stem(&k.0)) == norm(stem(&x.0)) && (k.1 - x.1).abs() < 1.0) {
            out.insert(x.0.clone(), Vec::new());
        } else if whole.contains(x) {
            kept.push(x);
        }
    }
    plan
}

/// 內嵌在音檔裡的 CUE 分成的歌；沒有內嵌、內容不合理，或 `rest`（同資料夾的其他檔案）已經有分好的，都是空的。
pub fn inside(path: &str, t: &Tags, rest: &[(String, Tags)]) -> Vec<(i64, Value)> {
    let Some(s) = tags::sheet(Path::new(path)).filter(|t| t.len() as u64 <= MAX).and_then(|t| Sheet::parse(&t)) else { return Vec::new() };
    let mut full = s.files.iter().filter(|f| !f.songs.is_empty());
    let (Some(d), None) = (full.next(), full.next()) else { return Vec::new() };
    songs(&s, d, t).filter(|l| split_already(path, l, rest, &vec![false; rest.len()]).is_none()).unwrap_or_default()
}

/// 可能內嵌 CUE 的格式。
pub fn embeds(name: &str) -> bool {
    ["flac", "ape", "wv", "tak", "tta", "wma", "mpc", "aac", "mka"].contains(&tags::ext(name).as_str())
}

pub(crate) fn digest(text: &str) -> String {
    Sha1::digest(text).iter().map(|b| format!("{b:02x}")).collect()
}

/// 代替檔案大小，存在 `files.size`：音檔或這一首的內容變了就不同，同一個檔案裡的每一首也都不同。
pub fn size(audio: i64, tags: &str) -> i64 {
    let h = Sha1::new().chain_update(audio.to_le_bytes()).chain_update(tags).finalize();
    i64::from_le_bytes(h[..8].try_into().expect("八個位元組")) & (i64::MAX >> 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUE: &str = "REM DATE 2004\r\nREM GENRE \"Anime\"\r\nPERFORMER \"甲\"\r\nTITLE \"歌集\"\r\nFILE \"CDImage.wav\" WAVE\r\n  TRACK 01 AUDIO\r\n    TITLE \"表示する\"\r\n    INDEX 01 00:00:00\r\n  TRACK 02 AUDIO\r\n    TITLE \"ソ\"\r\n    PERFORMER \"乙\"\r\n    INDEX 00 00:09:70\r\n    INDEX 01 00:10:15\r\n";

    #[test]
    fn paths() {
        assert_eq!((real("a/b.flac|03"), real("a/b.flac"), real("a|03/b.flac"), real("a/b|03")), ("a/b.flac", "a/b.flac", "a|03/b.flac", "a/b|03"));
        assert_eq!(part("x.ape", 7), "x.ape|07");
    }

    #[test]
    fn reads_a_sheet() {
        let s = Sheet::parse(CUE).unwrap();
        assert_eq!((s.title.as_str(), s.artist.as_str(), s.files[0].name.as_str(), s.files[0].songs.len()), ("歌集", "甲", "CDImage.wav", 2));
        assert_eq!((s.files[0].songs[1].start, s.files[0].songs[1].artist.as_str()), (10 * 75 + 15, "乙"));
    }

    #[test]
    fn encodings() {
        let none: &dyn Fn(&str) -> bool = &|_| false;
        let sjis = encoding_rs::SHIFT_JIS.encode(CUE).0;
        let utf16: Vec<u8> = "\u{feff}".encode_utf16().chain(CUE.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        for b in [CUE.as_bytes(), &sjis, &["\u{feff}".as_bytes(), CUE.as_bytes()].concat(), &utf16] {
            let s = Sheet::parse(&decode(b, none)).unwrap();
            assert_eq!((s.files[0].songs[0].title.as_str(), s.files[0].songs[1].title.as_str()), ("表示する", "ソ"));
        }
        // 讀得通的不只一種時，看檔名
        let gbk = encoding_rs::GB18030.encode("FILE \"音乐.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"你\"\nINDEX 01 00:00:00\n").0;
        assert!(decode(&gbk, &|n| n == "音乐.wav").contains("你"));
    }

    #[test]
    fn pregap_in_the_previous_file() {
        let s = Sheet::parse("FILE \"1.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nINDEX 00 03:00:00\nFILE \"2.wav\" WAVE\nINDEX 01 00:00:00\n").unwrap();
        assert_eq!(s.files.iter().map(|f| f.songs.iter().map(|x| x.n).collect::<Vec<_>>()).collect::<Vec<_>>(), [vec![1], vec![2]]);
    }

    #[test]
    fn wicked_sheets_are_refused() {
        for t in ["", "\0\0\0", "TRACK 01 AUDIO\nINDEX 01 00:00:00", "FILE \"a\" WAVE\nTRACK 01 AUDIO\nINDEX 01 99999999999999:00:00", "FILE \"a\" WAVE\nTRACK 01 AUDIO\nINDEX 01 -1:00:00",
                  "FILE \"a\" WAVE\nTRACK 00 AUDIO\nINDEX 01 00:00:00", "FILE \"a\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:61:00",
                  "FILE \"a\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\nTRACK 01 AUDIO\nINDEX 01 00:01:00"] {
            assert!(Sheet::parse(t).is_none(), "{t}");
        }
        let s = Sheet::parse(&format!("FILE \"a\" WAVE\nTRACK 01 AUDIO\nTITLE \"{}\"\nINDEX 01 00:00:00", "長\u{7}".repeat(100_000))).unwrap();
        assert_eq!(s.files[0].songs[0].title.chars().count(), 500);
        assert!(Sheet::parse(&"FILE x WAVE\n".repeat(100)).is_none());
        // 亂數不會當掉
        let mut b = CUE.as_bytes().to_vec();
        for i in 0..5000 {
            let at = fastrand::usize(..b.len());
            b[at] = fastrand::u8(..);
            if i % 50 == 0 {
                b = CUE.as_bytes().to_vec();
            }
            let _ = Sheet::parse(&decode(&b, &|_| false));
        }
    }

    #[test]
    fn times_must_fit_the_audio() {
        let s = Sheet::parse(CUE).unwrap();
        let t = |dur: f64| json!({"ok": true, "dur": dur, "title": "整張", "artist": ["全部"], "album": null, "year": null, "mb_track": "x"}).as_object().unwrap().clone();
        assert!(songs(&s, &s.files[0], &t(10.0)).is_none());
        let v = songs(&s, &s.files[0], &t(30.0)).unwrap();
        assert_eq!((&v[0].1["dur"], &v[0].1["cue"], &v[1].1["dur"], &v[1].1["cue"]), (&json!(10.2), &json!([0, 765]), &json!(19.8), &json!([765, null])));
        assert_eq!((&v[0].1["artist"], &v[1].1["artist"], &v[0].1["album"], &v[0].1["year"], v[0].1.get("mb_track")), (&json!(["甲"]), &json!(["乙"]), &json!("歌集"), &json!(2004), None));
        assert_eq!(range(v[1].1.as_object().unwrap()), Some((10.2, None)));
    }

    /// 旁邊多認出後來才加的格式：原本分好的整軌要一模一樣，最愛與紀錄才接得上。列出來的是分成幾首，0 是收起來的。
    #[test]
    fn what_was_split_stays_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let put = |file: &str| fs::write(dir.path().join("CD.cue"), CUE.replace("CDImage.wav", file)).unwrap();
        // 檔名裡寫著是什麼：分軌、花絮、有鎖的，其他都是整軌
        let info = |p: &str| {
            let n = Path::new(p).file_name().unwrap().to_str().unwrap();
            let (title, no, dur) = match n { _ if n.starts_with("01") => ("表示する", 1, 10.2), _ if n.starts_with("02") => ("ソ", 2, 19.8), _ if n.starts_with("花絮") => ("花絮", 9, 4.0), _ => ("整張", 0, 30.0) };
            json!({"ok": !n.contains("鎖") , "title": title, "track": no, "dur": dur}).as_object().unwrap().clone()
        };
        let of = |file: &str, audio: &[&str]| {
            put(file);
            let audio: Vec<String> = audio.iter().map(|a| a.to_string()).collect();
            cuts(dir.path().to_str().unwrap(), &audio, &["CD.cue".into()], &info).cuts.into_iter().map(|(k, v)| (k, v.len())).collect::<Vec<_>>()
        };
        let want = |list: &[(&str, usize)]| list.iter().map(|x| (x.0.to_string(), x.1)).collect::<Vec<_>>();
        for new in ["tak", "tta", "wma", "mpc", "aac", "mka"] {
            let (new, bonus, one, two) = (format!("CD.{new}"), format!("花絮.{new}"), format!("01 甲.{new}"), format!("02 乙.{new}"));
            for old in ["CD.flac", "CD.mp3", "CD.wv"] {
                let mut both = want(&[(old, 2), (&new, 0)]);
                both.sort();
                // 誰排在前面、CUE 寫的是哪一個，都不影響
                for file in ["CD.wav", old, &new, "別的名字.wav"] {
                    assert_eq!(of(file, &[&new, old]), both, "{file}");
                    assert_eq!(of(file, &[old, &new]), both, "{file}");
                }
                // 分好的是後來才認得的：不取代，兩份都列出來
                assert_eq!(of("CD.wav", &[&one, &two, old]), want(&[(old, 2)]));
            }
            // 檔名對不上、原本只有一個音檔，旁邊多了花絮
            assert_eq!(of("別的名字.wav", &[&bonus, "整張.flac"]), want(&[("整張.flac", 2)]));
            // 只有新的：照一般的規則
            assert_eq!((of("CD.wav", &[&new]), of("別的名字.wav", &["整張.mka"])), (want(&[(&new, 2)]), want(&[("整張.mka", 2)])));
            assert_eq!(of("CD.wav", &[&new, "01 甲.flac", "02 乙.flac"]), want(&[(&new, 0)]), "原本分好的留著");
            assert_eq!(of("CD.wav", &[&new, "01 甲.tta", "02 乙.tta"]), want(&[(&new, 0)]));
            // 分軌有版權鎖、放不出來：聽得到的整軌要留著
            assert_eq!(of("CD.wav", &[&new, "01 甲（鎖）.wma", "02 乙（鎖）.wma"]), want(&[(&new, 2)]));
        }
    }
}
