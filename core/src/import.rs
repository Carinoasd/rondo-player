//! 匯入清單：讀懂別的程式匯出的檔案，再和音樂庫比對。只看檔案內容，不連線、不開啟裡面寫的任何路徑。
//!
//! 支援的格式都有查證過的樣本：Roon 的 Excel 匯出（xlsx，以及舊版的 XML 試算表）、Soundiiz 的 CSV、M3U／M3U8。
//! 檔案內容不可信：大小、列數、文字長度都有上限，自報的長度一律先和剩餘大小比對。
use crate::charset;
use crate::ext::judge::tkey;
use crate::library::Result;
use crate::names;
use crate::tags::is_audio;
use crate::text::{is_space, norm};
use encoding_rs::{Encoding, BIG5, GBK, SHIFT_JIS, UTF_16BE, UTF_16LE, WINDOWS_1252};
use quick_xml::events::{BytesStart, Event};
use rayon::prelude::*;
use regex::Regex;
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

const MAX_FILE: usize = 24 << 20;
/// 解壓後單一檔案、全部加起來的上限
const MAX_PART: usize = 128 << 20;
const MAX_ALL: usize = 192 << 20;
const MAX_ROWS: usize = 100_000;
/// 一格最多這麼多字；全部留下來的文字最多這麼多位元組
const MAX_CELL: usize = 4000;
const MAX_TEXT: usize = 64 << 20;
const MAX_DEPTH: usize = 64;
const MAX_COLS: usize = 64;
const MAX_STRINGS: usize = 2_000_000;

const BROKEN: &str = "檔案不完整或已損壞";
const TOO_BIG: &str = "檔案太大";
const UNKNOWN: &str = "看不懂這個檔案";

/// 一列歌曲；空字串表示檔案沒有寫。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub path: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub disc: Option<i64>,
    pub no: Option<i64>,
    pub dur: Option<f64>,
    pub source: String,
    /// 整軌裡的一首：從檔案的第幾秒開始
    pub start: Option<f64>,
    /// 清單裡有同一張專輯的另一首同名歌：是哪幾首知道，誰先誰後不確定，見 `join`
    pub twin: bool,
    /// 使用者說不是的曲目，不能當成確定
    pub not: Vec<i64>,
}

#[derive(Debug)]
pub struct File {
    /// 建議的清單名稱
    pub title: String,
    pub format: &'static str,
    pub rows: Vec<Row>,
}

// ---------- 文字 ----------

/// 去掉控制字元與頭尾空白，並限制長度。
fn clean(s: &str) -> String {
    let t: String = s.chars().filter(|c| !c.is_control() || is_space(*c)).take(MAX_CELL).map(|c| if is_space(c) { ' ' } else { c }).collect();
    t.trim().to_string()
}

fn number(s: &str) -> Option<i64> {
    let n = s.trim().parse::<f64>().ok()?;
    (n.fract() == 0.0 && (1.0..=999_999.0).contains(&n)).then_some(n as i64)
}

fn stem(name: &str) -> &str {
    let file = name.rsplit(['/', '\\']).next().unwrap_or_default();
    file.rsplit_once('.').map_or(file, |x| x.0)
}

/// 比對用的鍵；整個都是符號的名稱保留符號。
fn key(s: &str) -> String {
    let k = tkey(s);
    if k.is_empty() { norm(s) } else { k }
}

/// 沒有標明編碼的舊檔案，挑音樂庫裡找得到最多項目的一種；一樣多的（多半是一首都沒有）看哪一種最像。
fn decode(data: &[u8], books: &Books) -> String {
    if let Some((enc, n)) = Encoding::for_bom(data) {
        return enc.decode_without_bom_handling(&data[n..]).0.into_owned();
    }
    if let [a, b, _, _, ..] = data {
        if (*a == 0) != (*b == 0) {
            let enc = if *a == 0 { UTF_16BE } else { UTF_16LE };
            return enc.decode_without_bom_handling(data).0.into_owned();
        }
    }
    if let Ok(s) = std::str::from_utf8(data) {
        return s.to_string();
    }
    let mut best: Option<(usize, String)> = None;
    for enc in charset::likely(data, [SHIFT_JIS, BIG5, GBK, WINDOWS_1252]) {
        let text = enc.decode_without_bom_handling(data).0;
        let hits = text.lines().filter(|l| !l.is_ascii() && l.len() <= MAX_CELL).take(500).map(|l| books.known(l)).sum();
        if best.as_ref().is_none_or(|b| hits > b.0) {
            best = Some((hits, text.into_owned()));
        }
    }
    best.unwrap_or_default().1
}

// ---------- 表格 ----------

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Col {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Disc,
    No,
    Path,
    Source,
}

/// 依欄位名稱對應，不看順序；其他欄位（Tags、Is Dup? 等）不讀。
fn column(name: &str) -> Option<Col> {
    Some(match tkey(name).as_str() {
        "title" => Col::Title,
        "artist" | "trackartists" => Col::Artist,
        "album" => Col::Album,
        "albumartist" => Col::AlbumArtist,
        "disc" => Col::Disc,
        "track" => Col::No,
        "path" => Col::Path,
        "source" => Col::Source,
        _ => return None,
    })
}

enum Head {
    Songs(HashMap<Col, usize>),
    Albums,
    No,
}

fn head(cells: &[String]) -> Head {
    let mut at = HashMap::new();
    for (i, c) in cells.iter().enumerate().filter(|c| c.1.len() <= 64) {
        if let Some(c) = column(c) {
            at.entry(c).or_insert(i);
        }
    }
    let has = |c| at.contains_key(&c);
    if !has(Col::Title) || at.len() < 2 {
        Head::No
    } else if !has(Col::Album) && !has(Col::Artist) && !has(Col::Path) {
        Head::Albums // 專輯匯出的 Title 是專輯名稱
    } else {
        Head::Songs(at)
    }
}

/// 逐列收下表格：先找標題列，之後只留需要的欄位。
#[derive(Default)]
struct Table {
    at: Option<HashMap<Col, usize>>,
    /// 還沒找到標題列時看過幾列
    seen: usize,
    albums: bool,
    rows: Vec<Row>,
    text: usize,
}

impl Table {
    fn push(&mut self, cells: &[String]) -> Result<()> {
        let Some(at) = &self.at else {
            if self.seen < 20 {
                self.seen += 1;
                match head(cells) {
                    Head::Songs(at) => self.at = Some(at),
                    Head::Albums => self.albums = true,
                    Head::No => {}
                }
            }
            return Ok(());
        };
        let get = |c| at.get(&c).and_then(|i| cells.get(*i)).map(|s| clean(s)).unwrap_or_default();
        let r = Row { path: get(Col::Path), title: get(Col::Title), artist: get(Col::Artist), album: get(Col::Album), album_artist: get(Col::AlbumArtist),
            disc: number(&get(Col::Disc)), no: number(&get(Col::No)), source: get(Col::Source), ..Row::default() };
        if r.title.is_empty() && r.path.is_empty() {
            return Ok(());
        }
        keep(&mut self.rows, &mut self.text, r)
    }

    /// 換下一張工作表；已經找到就不用再看。
    fn next(&mut self) -> bool {
        self.seen = 0;
        self.at.is_some()
    }

    fn done(self) -> Result<Vec<Row>> {
        match self.at {
            Some(_) => Ok(self.rows),
            None if self.albums => Err("這是專輯清單，沒有歌曲。請在 Roon 選取歌曲後再匯出".into()),
            None => Err("找不到歌名、專輯這些欄位".into()),
        }
    }
}

fn keep(rows: &mut Vec<Row>, text: &mut usize, r: Row) -> Result<()> {
    *text += [&r.path, &r.title, &r.artist, &r.album, &r.album_artist, &r.source].iter().map(|s| s.len()).sum::<usize>();
    if rows.len() >= MAX_ROWS {
        return Err("超過 10 萬首，請分成幾個檔案".into());
    }
    if *text > MAX_TEXT {
        return Err(TOO_BIG.into());
    }
    rows.push(r);
    Ok(())
}

// ---------- XML ----------

enum Node<'a> {
    Open(&'a str, &'a BytesStart<'a>),
    Close(&'a str),
    Text(&'a str),
}

/// 走過整份 XML。不接受 DTD，實體只認得內建的五個與字元編號，所以無從展開。
fn xml(text: &str, mut f: impl FnMut(Node) -> Result<()>) -> Result<()> {
    let mut r = quick_xml::Reader::from_str(text);
    let mut depth = 0usize;
    loop {
        match r.read_event().map_err(|_| BROKEN)? {
            Event::Start(e) => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(BROKEN.into());
                }
                f(Node::Open(e.local_name().as_ref(), &e))?;
            }
            Event::Empty(e) => {
                f(Node::Open(e.local_name().as_ref(), &e))?;
                f(Node::Close(e.local_name().as_ref()))?;
            }
            Event::End(e) => {
                depth = depth.saturating_sub(1);
                f(Node::Close(e.local_name().as_ref()))?;
            }
            Event::Text(t) => f(Node::Text(&t))?,
            Event::CData(t) => f(Node::Text(&t))?,
            Event::GeneralRef(x) => {
                let c = match &*x {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ => x.resolve_char_ref().ok().flatten(),
                };
                if let Some(c) = c {
                    f(Node::Text(c.encode_utf8(&mut [0; 4])))?;
                }
            }
            Event::DocType(_) => return Err(BROKEN.into()),
            Event::Eof if depth == 0 => return Ok(()),
            Event::Eof => return Err(BROKEN.into()),
            _ => {}
        }
    }
}

fn attr(e: &BytesStart, name: &str) -> Option<String> {
    e.attributes().with_checks(false).flatten().find(|a| a.key.local_name().as_ref() == name).map(|a| a.value.into_owned())
}

fn add(to: &mut String, s: &str) {
    // 位元組數只是粗略的上限，字數之後由 `clean` 再限制一次
    if to.len() < MAX_CELL * 4 {
        to.extend(s.chars().take(MAX_CELL));
    }
}

fn put(cells: &mut Vec<String>, i: usize, v: String) {
    if i < MAX_COLS {
        if cells.len() <= i {
            cells.resize(i + 1, String::new());
        }
        cells[i] = v;
    }
}

/// 舊版 Roon 的 .xls 其實是 XML 試算表；`ss:Index` 表示中間跳過了空格。
fn spreadsheet(text: &str) -> Result<Vec<Row>> {
    let mut t = Table::default();
    let (mut cells, mut at, mut on, mut now, mut skip) = (Vec::new(), 0usize, false, String::new(), false);
    xml(text, |n| {
        match n {
            _ if skip => {}
            Node::Open("Row", _) => (cells, at) = (Vec::new(), 0),
            Node::Open("Cell", e) => {
                if let Some(i) = attr(e, "Index").and_then(|i| i.parse::<usize>().ok()).filter(|i| *i > 0) {
                    at = i - 1;
                }
                now.clear();
            }
            Node::Open("Data", _) => on = true,
            Node::Text(s) if on => add(&mut now, s),
            Node::Close("Data") => on = false,
            Node::Close("Cell") => {
                put(&mut cells, at, std::mem::take(&mut now));
                at = at.saturating_add(1);
            }
            Node::Close("Row") => t.push(&cells)?,
            Node::Close("Worksheet") => skip = t.next(),
            _ => {}
        }
        Ok(())
    })?;
    t.done()
}

/// 儲存格位置 `C5` 的欄，從 0 起算。
fn letters(r: &str) -> Option<usize> {
    let a = r.bytes().take_while(u8::is_ascii_alphabetic).take(4).fold(0usize, |n, b| n * 26 + (b.to_ascii_uppercase() - b'A') as usize + 1);
    a.checked_sub(1)
}

/// 共用字串：一個項目可能分成好幾段格式，`rPh` 是注音不算內容。
fn shared(text: &str) -> Result<Vec<String>> {
    let (mut out, mut now, mut on, mut ruby) = (Vec::new(), String::new(), false, false);
    let mut size = 0;
    xml(text, |n| {
        match n {
            Node::Open("rPh", _) => ruby = true,
            Node::Close("rPh") => ruby = false,
            Node::Open("t", _) => on = !ruby,
            Node::Close("t") => on = false,
            Node::Text(s) if on => add(&mut now, s),
            Node::Close("si") => {
                size += now.len();
                out.push(std::mem::take(&mut now));
                if out.len() > MAX_STRINGS || size > MAX_PART {
                    return Err(TOO_BIG.into());
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(out)
}

fn sheet(text: &str, strings: &[String], t: &mut Table) -> Result<()> {
    let (mut cells, mut at, mut on, mut now, mut kind, mut ruby) = (Vec::new(), 0usize, false, String::new(), String::new(), false);
    xml(text, |n| {
        match n {
            Node::Open("row", _) => (cells, at) = (Vec::new(), 0),
            Node::Open("c", e) => {
                at = attr(e, "r").and_then(|r| letters(&r)).unwrap_or(at);
                kind = attr(e, "t").unwrap_or_default();
                now.clear();
            }
            Node::Open("rPh", _) => ruby = true,
            Node::Close("rPh") => ruby = false,
            Node::Open("v" | "t", _) => on = !ruby,
            Node::Close("v" | "t") => on = false,
            Node::Text(s) if on => add(&mut now, s),
            Node::Close("c") => {
                let v = std::mem::take(&mut now);
                let v = match kind.as_str() {
                    "s" => v.trim().parse::<usize>().ok().and_then(|i| strings.get(i)).cloned().unwrap_or_default(),
                    "e" => String::new(),
                    _ => v,
                };
                put(&mut cells, at, v);
                at = at.saturating_add(1);
            }
            Node::Close("row") => t.push(&cells)?,
            _ => {}
        }
        Ok(())
    })
}

// ---------- ZIP ----------

/// 只讀得懂 xlsx 用到的部分。大小以實際解壓的結果為準，不信檔案自己寫的。
struct Zip<'a> {
    data: &'a [u8],
    parts: Vec<(String, u16, usize, usize)>,
    left: usize,
}

fn le(d: &[u8], at: usize, n: usize) -> Option<usize> {
    Some(d.get(at..at.checked_add(n)?)?.iter().rev().fold(0, |x, b| x << 8 | *b as usize))
}

impl<'a> Zip<'a> {
    fn open(data: &'a [u8]) -> Option<Self> {
        let from = data.len().saturating_sub(65_557);
        let end = from + data[from..].windows(4).rposition(|w| w == b"PK\x05\x06")?;
        let (n, mut at) = (le(data, end + 10, 2)?, le(data, end + 16, 4)?);
        let mut parts = Vec::new();
        for _ in 0..n.min(2000) {
            if data.get(at..at.checked_add(4)?)? != b"PK\x01\x02" {
                return None;
            }
            let (flags, method, size) = (le(data, at + 8, 2)?, le(data, at + 10, 2)?, le(data, at + 20, 4)?);
            let (name, extra, note, start) = (le(data, at + 28, 2)?, le(data, at + 30, 2)?, le(data, at + 32, 2)?, le(data, at + 42, 4)?);
            let text = String::from_utf8_lossy(data.get(at + 46..at + 46 + name)?).replace('\\', "/").to_lowercase();
            if flags & 1 == 0 {
                parts.push((text, method as u16, size, start));
            }
            at += 46 + name + extra + note;
        }
        Some(Self { data, parts, left: MAX_ALL })
    }

    fn read(&mut self, name: &str) -> Result<Option<String>> {
        let Some((_, method, size, start)) = self.parts.iter().find(|p| p.0 == name) else { return Ok(None) };
        let body = (|| {
            if self.data.get(*start..start.checked_add(4)?)? != b"PK\x03\x04" {
                return None;
            }
            let from = start + 30 + le(self.data, start + 26, 2)? + le(self.data, start + 28, 2)?;
            self.data.get(from..from.checked_add(*size)?)
        })().ok_or(BROKEN)?;
        let most = MAX_PART.min(self.left);
        let mut out = Vec::new();
        match method {
            0 => out.extend_from_slice(body),
            8 => {
                flate2::read::DeflateDecoder::new(body).take(most as u64 + 1).read_to_end(&mut out).map_err(|_| BROKEN)?;
            }
            _ => return Err(BROKEN.into()),
        }
        if out.len() > most {
            return Err(TOO_BIG.into());
        }
        self.left -= out.len();
        let out = String::from_utf8(out).map_err(|_| BROKEN)?;
        Ok(Some(match out.strip_prefix('\u{feff}') {
            Some(s) => s.to_string(),
            None => out,
        }))
    }
}

fn xlsx(data: &[u8]) -> Result<Vec<Row>> {
    let mut z = Zip::open(data).ok_or(BROKEN)?;
    let mut sheets: Vec<String> = z.parts.iter().map(|p| p.0.clone()).filter(|n| n.starts_with("xl/worksheets/") && n.ends_with(".xml")).collect();
    if sheets.is_empty() {
        return Err("這不是 Excel 檔".into());
    }
    // sheet10 要排在 sheet2 後面
    sheets.sort_by_key(|n| (n.len(), n.clone()));
    let strings = z.read("xl/sharedstrings.xml")?.map(|t| shared(&t)).transpose()?.unwrap_or_default();
    let mut t = Table::default();
    for name in sheets.iter().take(50) {
        if let Some(text) = z.read(name)? {
            sheet(&text, &strings, &mut t)?;
        }
        if t.next() {
            break;
        }
    }
    t.done()
}

// ---------- CSV ----------

/// 一次交出一列；引號裡可以有分隔符號與換行。
fn csv(text: &str, by: char, mut each: impl FnMut(&[String]) -> Result<bool>) -> Result<()> {
    let (mut cells, mut now) = (Vec::new(), String::new());
    let mut quoted = false;
    let mut it = text.chars().peekable();
    // 不是從頭開始的引號是內容的一部分
    let mut fresh = true;
    while let Some(c) = it.next() {
        if quoted {
            if c != '"' {
                now.push(c);
            } else if it.next_if_eq(&'"').is_some() {
                now.push('"');
            } else {
                quoted = false;
            }
        } else if c == '"' && fresh {
            (quoted, fresh) = (true, false);
        } else if c == by || c == '\n' {
            if cells.len() < MAX_COLS {
                cells.push(std::mem::take(&mut now));
            }
            now.clear();
            fresh = true;
            if c == '\n' && !each(&std::mem::take(&mut cells))? {
                return Ok(());
            }
        } else if c != '\r' {
            now.push(c);
            fresh = false;
        }
    }
    if quoted {
        return Err(BROKEN.into());
    }
    if !now.is_empty() || !cells.is_empty() {
        cells.push(now);
        each(&cells)?;
    }
    Ok(())
}

/// 第一列認得出欄位名稱才是 CSV。
fn separator(text: &str) -> Option<char> {
    let first: String = text.lines().find(|l| !l.trim().is_empty())?.chars().take(2000).collect();
    [';', ',', '\t'].into_iter().find(|by| {
        let mut hit = false;
        let _ = csv(&first, *by, |c| { hit = !matches!(head(c), Head::No); Ok(false) });
        hit
    })
}

// ---------- M3U ----------

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = |k: usize| b.get(k).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `file:///D:/a.flac`、`file://伺服器/分享/a.flac` 換成一般寫法；其他網址回傳 None。
fn local(line: &str) -> Option<String> {
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9+.-]+://").expect("內建的規則"));
    let Some(m) = URL.find(line) else { return Some(line.to_string()) };
    if !m.as_str().eq_ignore_ascii_case("file://") {
        return None;
    }
    let rest = unescape(&line[m.end()..]);
    let rest = rest.strip_prefix("localhost").filter(|r| r.starts_with('/')).unwrap_or(&rest);
    Some(match rest.strip_prefix('/') {
        Some(r) if r.as_bytes().get(1) == Some(&b':') => r.to_string(),
        Some(_) => rest.to_string(),
        None => format!("//{rest}"),
    })
}

/// 檔名開頭的 `1-02 `、`02. `：碟號、曲號、剩下的歌名。
fn numbered(stem: &str) -> (Option<i64>, Option<i64>, &str) {
    static LEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:(\d{1,2})-)?(\d{1,3})(?:\s*\.\s*|\s+-\s+|[\s_]+)(\S.*)$").expect("內建的規則"));
    match LEAD.captures(stem) {
        Some(c) => (c.get(1).and_then(|m| number(m.as_str())), number(&c[2]), c.get(3).map_or("", |m| m.as_str())),
        None => (None, None, stem),
    }
}

fn is_disc(folder: &str) -> bool {
    static DISC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:disc|disk|cd)[\s._-]*\d{1,3}$").expect("內建的規則"));
    DISC.is_match(folder)
}

fn m3u(text: &str) -> Result<(Option<String>, Vec<Row>)> {
    let (mut name, mut rows, mut size) = (None, Vec::new(), 0);
    let mut info: Option<(Option<f64>, String)> = None;
    let mut start = None;
    let mut sure = false;
    for line in text.lines().map(|l| l.trim_matches(|c| is_space(c) || c == '\u{feff}')).filter(|l| !l.is_empty()) {
        if let Some(rest) = line.strip_prefix('#') {
            let tag = |t: &str| rest.get(..t.len()).filter(|x| x.eq_ignore_ascii_case(t)).map(|_| &rest[t.len()..]);
            if tag("EXTM3U").is_some() {
                sure = true;
            } else if let Some(x) = tag("EXTINF:") {
                let (n, t) = x.split_once(',').unwrap_or((x, ""));
                let dur = n.split_whitespace().next().and_then(|n| n.parse::<f64>().ok()).filter(|d| *d > 0.0 && *d < 1e6);
                info = Some((dur, clean(t)));
            } else if let Some(x) = tag("EXTVLCOPT:start-time=") {
                start = x.trim().parse::<f64>().ok().filter(|t| (0.0..1e6).contains(t));
            } else if let Some(x) = tag("PLAYLIST:") {
                name = Some(clean(x)).filter(|x| !x.is_empty());
            }
            continue;
        }
        let (dur, shown) = info.take().unwrap_or_default();
        let (artist, title) = shown.split_once(" - ").map_or(("", shown.as_str()), |(a, t)| (a.trim(), t.trim()));
        let mut r = Row { artist: artist.into(), title: title.into(), dur, start: start.take(), ..Row::default() };
        match local(line) {
            None => {
                sure = true;
                r.source = "stream".into();
                if r.title.is_empty() {
                    r.title = clean(line.split(['?', '#']).next().unwrap_or_default());
                }
            }
            Some(path) => {
                sure |= is_audio(&path);
                r.path = clean(&path);
                let mut parts = r.path.rsplit(['/', '\\']).filter(|p| !p.is_empty() && *p != "." && *p != "..");
                let (disc, no, bare) = numbered(stem(parts.next().unwrap_or_default()));
                if r.title.is_empty() {
                    r.title = bare.to_string();
                }
                (r.disc, r.no) = (disc, no);
                r.album = parts.by_ref().find(|p| !is_disc(p)).filter(|p| !p.ends_with(':')).unwrap_or_default().to_string();
                // Roon 匯出的是「演出者/專輯/歌」的相對路徑；絕對路徑的上一層不一定是演出者
                if r.path.starts_with('.') {
                    r.album_artist = parts.next().unwrap_or_default().to_string();
                }
            }
        }
        keep(&mut rows, &mut size, r)?;
    }
    if sure { Ok((name, rows)) } else { Err(UNKNOWN.into()) }
}

// ---------- 讀檔 ----------

/// 看內容決定格式，不看副檔名。錯誤訊息直接給使用者看。
pub fn read(name: &str, data: &[u8], books: &Books) -> Result<File> {
    if data.len() > MAX_FILE {
        return Err(TOO_BIG.into());
    }
    let mut title = clean(stem(name)).chars().take(200).collect::<String>();
    let (format, rows) = if data.starts_with(b"PK\x03\x04") {
        ("xlsx", xlsx(data)?)
    } else if data.starts_with(&[0xd0, 0xcf, 0x11, 0xe0]) {
        return Err("不支援這種舊的 Excel 檔，請另存成 .xlsx".into());
    } else {
        let text = decode(data, books);
        let start = text.trim_start();
        if start.starts_with('<') {
            let top: String = start.chars().take(4000).collect();
            if !top.contains("urn:schemas-microsoft-com:office:spreadsheet") {
                return Err(UNKNOWN.into());
            }
            ("xls", spreadsheet(start)?)
        } else if let Some(by) = separator(&text) {
            let mut t = Table::default();
            csv(&text, by, |c| t.push(c).map(|_| true))?;
            ("csv", t.done()?)
        } else {
            let (own, rows) = m3u(&text)?;
            title = own.map_or(title, |t| t.chars().take(200).collect());
            ("m3u", rows)
        }
    };
    if rows.is_empty() {
        return Err("檔案裡沒有歌曲".into());
    }
    Ok(File { title: if title.is_empty() { "匯入的清單".into() } else { title }, format, rows })
}

/// 引號、分號、逗號在 CSV 裡可能被換掉，不比；其他的都要相同，同一張專輯裡的「In the Flesh?」和「In the Flesh」是兩首。
fn plain(s: &str) -> String {
    exact(s).replace(['"', ';', ','], "")
}

/// 歌名與專輯相同的兩列，其他的對不對得上。Soundiiz 的 CSV 沒有碟號與曲號，沒寫的不能比；
/// 演出者寫幾位、怎麼隔開也可能不同，有一位相同就算。
fn fits(csv: &Row, excel: &Row) -> bool {
    fn by(r: &Row) -> &str {
        if r.artist.is_empty() { &r.album_artist } else { &r.artist }
    }
    let who = |s: &str| -> HashSet<String> { names::parse(&[s], true).into_iter().flat_map(|c| [Some(c.name), c.character]).flatten().map(|n| names::key(&n)).collect() };
    let n = |a: Option<i64>, b: Option<i64>| a.is_none() || b.is_none() || a == b;
    if !n(csv.disc, excel.disc) || !n(csv.no, excel.no) || !csv.album_artist.is_empty() && key(&csv.album_artist) != key(&excel.album_artist) {
        return false;
    }
    if key(by(csv)) == key(by(excel)) {
        return true;
    }
    // 只寫「Various Artists」的拆不出人名，和沒寫一樣
    let (a, b) = (who(by(csv)), who(by(excel)));
    a.is_empty() || b.is_empty() || !a.is_disjoint(&b) || csv.album_artist.is_empty() && !a.is_disjoint(&who(&excel.album_artist))
}

/// 同一份清單的兩種匯出：CSV 的順序是對的但沒有路徑，Excel 有路徑。每一首都對得上才合成一份，順序照 CSV，內容照 Excel。
pub fn join(csv: &mut File, excel: &File) -> bool {
    if csv.format != "csv" || !matches!(excel.format, "xlsx" | "xls") || csv.rows.len() != excel.rows.len() {
        return false;
    }
    let song = |r: &Row| (plain(&r.title), plain(&r.album));
    if csv.rows.iter().zip(&excel.rows).all(|(a, b)| song(a) == song(b) && fits(a, b)) {
        csv.rows.clone_from(&excel.rows);
        return true;
    }
    // Excel 的順序可能不同：歌名與專輯相同的放在一起，記下每一首出現幾次。同名的多到不合理就不合，免得比太久
    let mut left: HashMap<_, Vec<(&Row, usize)>> = HashMap::new();
    for r in &excel.rows {
        let list = left.entry(song(r)).or_default();
        if let Some(x) = list.iter_mut().find(|x| x.0 == r) {
            x.1 += 1;
        } else if list.len() < 100 {
            list.push((r, 1));
        } else {
            return false;
        }
    }
    if left.values().map(|l| l.len() * l.iter().map(|x| x.1).sum::<usize>()).sum::<usize>() > 1_000_000 {
        return false;
    }
    let mut out = Vec::with_capacity(csv.rows.len());
    for r in &csv.rows {
        let Some(list) = left.get_mut(&song(r)) else { return false };
        let fit: Vec<_> = list.iter_mut().filter(|x| fits(r, x.0)).collect();
        let twin = fit.len() > 1;
        // CSV 沒寫是哪一首的，照碟號與曲號排：整張專輯都在清單裡時就是這個順序
        let Some(x) = fit.into_iter().filter(|x| x.1 > 0).min_by_key(|x| (x.0.disc, x.0.no)) else { return false };
        x.1 -= 1;
        out.push(Row { twin: twin || r.twin, ..x.0.clone() });
    }
    csv.rows = out;
    true
}

// ---------- 比對 ----------

struct Album {
    key: String,
    artist: String,
    who: Vec<i64>,
}

struct Track {
    id: i64,
    path: String,
    title: String,
    /// 只差全半形與空白時相同，大小寫不同就不同
    exact: String,
    album: usize,
    artist: String,
    who: Vec<i64>,
    disc: i64,
    no: i64,
    dur: f64,
    /// 整軌裡的一首：`path` 是整個檔案
    start: Option<f64>,
}

/// 音樂庫裡供比對用的索引。
#[derive(Default)]
pub struct Books {
    tracks: Vec<Track>,
    albums: Vec<Album>,
    people: HashMap<String, i64>,
    titles: HashMap<String, Vec<u32>>,
    /// 去掉版本說明的歌名
    bases: HashMap<String, Vec<u32>>,
    files: HashMap<String, Vec<u32>>,
    /// 路徑的最後兩段、三段
    two: HashMap<String, Vec<u32>>,
    three: HashMap<String, Vec<u32>>,
    /// 歌名的讀音（羅馬字）
    read: HashMap<String, Vec<u32>>,
    /// Rondo 自己的音樂資料夾，寫法和 `flat` 相同，結尾有斜線
    roots: Vec<String>,
    /// 掃描完自己接的，沒有人看預覽
    pub(crate) alone: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Sure(i64),
    /// 最像的在前，最多 8 個
    Maybe(Vec<i64>),
    None,
}

/// Windows 不分大小寫，斜線兩種都有人寫；macOS 匯出的假名是拆開的。
fn flat(path: &str) -> String {
    path.nfc().collect::<String>().replace('\\', "/").to_lowercase()
}

fn tail(path: &str, n: usize) -> Option<&str> {
    let mut parts = path.rmatch_indices('/');
    let at = parts.nth(n - 1).map(|m| m.0 + 1).or_else(|| (path.matches('/').count() + 1 == n).then_some(0))?;
    let t = &path[at..];
    (!t.starts_with('/') && !t.split('/').any(|p| matches!(p, "" | "." | ".."))).then_some(t)
}

/// 比對用的最後幾段。「Disc 1/01 歌」只算一段：每張多碟的專輯都有，不能當成多對上一層資料夾。
fn place(path: &str, n: usize) -> Option<&str> {
    tail(path, n + path.rsplit('/').nth(1).is_some_and(is_disc) as usize)
}

/// 歌名後面第一個括號或破折號之前的部分。
fn base(title: &str) -> &str {
    static CUT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*[(（\[［【<＜〈~～〜]|\s+[-－–—]").expect("內建的規則"));
    CUT.find(title).filter(|m| m.start() > 0).map_or(title, |m| &title[..m.start()])
}

fn exact(title: &str) -> String {
    title.nfkc().filter(|c| !is_space(*c)).collect()
}

fn album_key(title: &str) -> String {
    static DISC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[\s\[(（_-]*\b(?:disc|disk|cd)[\s._-]*\d{1,3}\s*[\])）]?\s*$").expect("內建的規則"));
    let t = DISC.replace(title, "");
    key(if t.is_empty() { title } else { &t })
}

/// 一首候選和檔案這一列比起來：分數，以及有沒有哪一項對不上。
struct Match {
    at: u32,
    score: i32,
    clash: bool,
    album: bool,
    artist: Option<bool>,
    other: bool,
}

/// 檔案這一列，先算好比對用的鍵。
struct Want {
    exact: String,
    album: String,
    artist: Names,
    album_artist: Names,
    disc: Option<i64>,
    no: Option<i64>,
    dur: Option<f64>,
}

struct Names {
    key: String,
    who: Vec<i64>,
}

impl Names {
    /// 沒寫就不能判斷；有共同的人就算相同。
    fn same(&self, sides: &[(&str, &[i64])]) -> Option<bool> {
        if self.key.is_empty() || sides.iter().all(|s| s.0.is_empty()) {
            return None;
        }
        Some(sides.iter().any(|(k, who)| *k == self.key || self.who.iter().any(|w| who.contains(w))))
    }
}

/// 路徑對上的程度：整條相同、三段以上相同、資料夾與檔名相同、檔名只有數字；整軌只知道是哪個檔案，不知道是裡面哪一首。
enum Trust {
    Same,
    Full,
    Name,
    Weak,
    Whole,
}

impl Books {
    pub fn load(db: &Connection) -> Result<Self> {
        let mut x = Self::brief(db)?;
        // 只是多給幾個候選；讀不到讀音不影響匯入
        for (id, reads) in crate::romaji::readings(db).map(|r| r.tracks).unwrap_or_default() {
            if let Ok(i) = x.tracks.binary_search_by_key(&id, |t| t.id) {
                for r in reads.into_iter().filter(|r| r.len() >= 2) {
                    x.read.entry(r).or_default().push(i as u32);
                }
            }
        }
        Ok(x)
    }

    /// 少了讀音，只夠找確定的。
    pub(crate) fn brief(db: &Connection) -> Result<Self> {
        fn all<T>(db: &Connection, sql: &str, f: impl FnMut(&rusqlite::Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
            let mut q = db.prepare_cached(sql).map_err(|e| e.to_string())?;
            let r = q.query_map([], f).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>();
            r.map_err(|e| e.to_string())
        }
        let folders: Vec<String> = crate::library::kv_get(db, "folders").and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default();
        let text = |r: &rusqlite::Row, i| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(i)?.unwrap_or_default());
        let mut x = Self { people: all(db, "SELECT key,id FROM people WHERE n>0", |r| Ok((r.get(0)?, r.get(1)?)))?.into_iter().collect(),
            roots: folders.iter().map(|r| format!("{}/", flat(r).trim_matches('/'))).collect(), ..Self::default() };
        let mut at = HashMap::new();
        for (id, title, artist) in all(db, "SELECT id,title,artist FROM albums WHERE n>0", |r| Ok((r.get::<_, i64>(0)?, text(r, 1)?, text(r, 2)?)))? {
            at.insert(id, x.albums.len());
            x.albums.push(Album { key: album_key(&title), artist: key(&artist), who: Vec::new() });
        }
        for (id, p, c) in all(db, "SELECT album_id,person_id,char_id FROM album_artists", |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<i64>>(2)?)))? {
            if let Some(i) = at.get(&id) {
                x.albums[*i].who.extend(p.into_iter().chain(c));
            }
        }
        let rows = all(db, "SELECT t.id,t.path,t.title,t.album_id,t.artist,COALESCE(s.no,t.disc),t.no,t.dur,CASE WHEN instr(t.path,'|')>0 AND json_valid(f.tags) THEN CAST(json_extract(f.tags,'$.cue[0]') AS REAL) END FROM tracks t JOIN files f ON f.id=t.id LEFT JOIN lb_disc s ON s.album_id=t.album_id ORDER BY t.id", |r| Ok((r.get::<_, i64>(0)?, text(r, 1)?, text(r, 2)?, r.get::<_, i64>(3)?, text(r, 4)?,
            r.get::<_, Option<i64>>(5)?.unwrap_or(0), r.get::<_, Option<i64>>(6)?.unwrap_or(0), r.get::<_, Option<f64>>(7)?.unwrap_or(0.0), r.get::<_, Option<f64>>(8)?)))?;
        let made: Vec<(Track, String)> = rows.into_par_iter().filter_map(|(id, path, title, album, artist, disc, no, dur, cue)| Some((Track { id, path: flat(crate::cue::real(&path)), title: key(&title), exact: exact(&title), album: *at.get(&album)?,
            artist: key(&artist), who: Vec::new(), disc, no, dur, start: cue.filter(|_| crate::cue::is_part(&path)).map(|n| n / 75.0) }, key(base(&title))))).collect();
        let mut ids = HashMap::new();
        for (i, (t, base)) in made.into_iter().enumerate() {
            let n = i as u32;
            ids.insert(t.id, i);
            x.titles.entry(t.title.clone()).or_default().push(n);
            x.bases.entry(base).or_default().push(n);
            for (map, s) in [(&mut x.files, tail(&t.path, 1)), (&mut x.two, place(&t.path, 2)), (&mut x.three, place(&t.path, 3))] {
                if let Some(s) = s {
                    map.entry(s.to_string()).or_default().push(n);
                }
            }
            x.tracks.push(t);
        }
        for (id, p, c) in all(db, "SELECT track_id,person_id,char_id FROM credits WHERE role='artist'", |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<i64>>(2)?)))? {
            if let Some(i) = ids.get(&id) {
                x.tracks[*i].who.extend(p.into_iter().chain(c));
            }
        }
        Ok(x)
    }

    /// 這一行有幾個檔名或名稱是音樂庫裡有的；用來判斷編碼。英文的名稱用哪一種解開都一樣，不算。
    fn known(&self, line: &str) -> usize {
        let file = tail(&flat(line.trim()), 1).is_some_and(|f| self.files.contains_key(f));
        file as usize * 2 + line.split([';', ',', '\t']).filter(|c| { let k = key(c.trim_matches(['"', ' '])); !k.is_ascii() && (self.titles.contains_key(&k) || self.people.contains_key(&k)) }).count()
    }

    fn names(&self, s: &str) -> Names {
        let mut who: Vec<i64> = names::parse(&[s], true).iter().flat_map(|c| [Some(&c.name), c.character.as_ref()]).flatten().filter_map(|n| self.people.get(&names::key(n)).copied()).collect();
        who.dedup();
        Names { key: key(s), who }
    }

    fn compare(&self, w: &Want, at: u32) -> Match {
        let t = &self.tracks[at as usize];
        let a = &self.albums[t.album];
        let own: (&str, &[i64]) = (&t.artist, &t.who);
        let album: (&str, &[i64]) = (&a.artist, &a.who);
        let artist = w.artist.same(&[own, album]).or_else(|| w.album_artist.same(&[album, own]));
        let same_album = (!w.album.is_empty() && !a.key.is_empty()).then(|| w.album == a.key);
        let n = |x: Option<i64>, y: i64| x.filter(|_| y > 0).map(|x| x == y);
        let (no, disc) = (n(w.no, t.no), n(w.disc, t.disc));
        let dur = w.dur.filter(|_| t.dur > 0.0).map(|d| (d - t.dur).abs() <= 2.0);
        let mut score = (w.exact == t.exact) as i32;
        for (x, much) in [(same_album, 4), (artist, 3), (no, 2), (dur, 2), (disc, 1)] {
            score += x.map_or(0, |x| if x { much } else { -much });
        }
        let yes = |x: Option<bool>| x == Some(true);
        Match { at, score, clash: [same_album, artist, no, disc, dur].contains(&Some(false)), album: yes(same_album), artist, other: yes(no) || yes(dur) }
    }

    /// 路徑對得上的：後面相同的段數最多而且只有一個。
    fn by_path(&self, path: &str, start: Option<f64>, not: &[i64]) -> Option<(u32, Trust)> {
        let p = flat(path);
        let p = p.trim_start_matches(['.', '/']);
        for (map, n) in [(&self.three, 3), (&self.two, 2)] {
            let all: Vec<u32> = place(p, n).and_then(|k| map.get(k)).into_iter().flatten().copied().filter(|i| !not.contains(&self.tracks[*i as usize].id)).collect();
            if all.is_empty() {
                continue;
            }
            // 整軌的要從同一個時間開始；只寫整個檔案的不猜是哪一首
            let list: Vec<u32> = all.iter().copied().filter(|i| match (self.tracks[*i as usize].start, start) { (Some(a), Some(b)) => (a - b).abs() < 0.02, (a, _) => a.is_none() }).collect();
            if list.is_empty() {
                if start.is_none() {
                    return Some((all[0], Trust::Whole));
                }
                continue;
            }
            let whole = |i: &u32| self.tracks[*i as usize].path.trim_start_matches('/') == p;
            if let Some(i) = list.iter().copied().find(whole) {
                return Some((i, Trust::Same));
            }
            if let [one] = list[..] {
                // 只有資料夾名與檔名相同時，檔名至少要有字，「BEST/01」到處都是
                let words = tail(p, 1).map(stem).unwrap_or_default().chars().filter(|c| c.is_alphabetic()).count();
                return Some((one, if n == 3 { Trust::Full } else if words >= 2 { Trust::Name } else { Trust::Weak }));
            }
            let deep = |i: &u32| self.tracks[*i as usize].path.rsplit('/').zip(p.rsplit('/')).take_while(|(a, b)| a == b).count();
            let best = list.iter().map(deep).max()?;
            let mut top = list.iter().filter(|i| deep(i) == best);
            let (first, more) = (*top.next()?, top.next().is_some());
            return (!more && best > n).then_some((first, Trust::Full));
        }
        None
    }

    /// 路徑裡有沒有寫到這首的演出者：匯出的有寫是 true；只有音樂庫這邊有寫是 false，那多半是別人的同名專輯。
    fn owner(&self, at: u32, path: &str) -> Option<bool> {
        let t = &self.tracks[at as usize];
        let a = &self.albums[t.album];
        // 太短的名字到處都有，要整個資料夾同名才算
        let his = |x: &str| {
            let k = key(x);
            [&t.artist, &a.artist].iter().any(|n| n.len() > 3 && k.contains(n.as_str())) || self.people.get(&names::key(x)).is_some_and(|p| t.who.contains(p) || a.who.contains(p))
        };
        let named = |p: &str| p.split('/').any(his);
        if path.is_empty() { None } else if named(&flat(path)) { Some(true) } else { named(&t.path).then_some(false) }
    }

    /// 對上的那幾段再往上一層，兩邊都有、卻不同：多半是別張專輯底下同名的資料夾，像「BD Vol.1/特典CD」。音樂資料夾本身不算。
    fn apart(&self, at: u32, path: &str) -> bool {
        let t = self.tracks[at as usize].path.trim_start_matches('/');
        let p = flat(path);
        self.roots.iter().find_map(|r| t.strip_prefix(r.as_str())).is_some_and(|t| t.rsplit('/').zip(p.trim_start_matches(['.', '/']).rsplit('/')).any(|(a, b)| a != b))
    }

    pub fn find(&self, r: &Row) -> Hit {
        let name = stem(&r.path);
        // 在自己的音樂資料夾底下：整條路徑對不上，就是還沒掃描到，或已經搬走
        let own = { let p = flat(&r.path); self.roots.iter().any(|x| p.trim_start_matches('/').starts_with(x)) };
        let mut first = None;
        let want = Want { exact: exact(&r.title), album: album_key(&r.album), artist: self.names(&r.artist), album_artist: self.names(&r.album_artist), disc: r.disc, no: r.no, dur: r.dur };
        if let Some((at, trust)) = Some(&r.path).filter(|p| !p.is_empty()).and_then(|p| self.by_path(p, r.start, &r.not)) {
            let t = &self.tracks[at as usize];
            // 歌名是從檔名來的就不算另外的證據；播放清單的顯示文字常把演出者和歌名混在一起
            let given = key(&r.title);
            let shown = key(&format!("{}{}", r.artist, r.title));
            let agree = given.is_empty() || r.title == name || r.title == numbered(name).2 || shown.contains(&t.title) || t.title.contains(&given);
            let other = self.compare(&want, at);
            // 就是這個檔案，Roon 只是把歌名換成羅馬字或別的語言；同一種文字卻不同名的，檔案可能換過了
            let ascii = |s: &str| !s.chars().any(|c| c.is_alphabetic() && !c.is_ascii());
            if matches!(trust, Trust::Same) && ascii(&given) != ascii(&t.title) {
                return Hit::Sure(t.id);
            }
            let says = self.owner(at, &r.path);
            let apart = || self.apart(at, &r.path);
            let enough = match trust {
                Trust::Same => true,
                Trust::Whole => false,
                // 同一個人、同樣的資料夾名與檔名，專輯名和再上一層卻都不同的是另一卷（BD Vol.1、Vol.2 的「特典CD」）：預覽時有人看，自己接的不行
                _ if other.artist == Some(true) => !self.alone || other.album || !apart(),
                // Roon 會把演出者換成羅馬字，寫得不一樣時看路徑
                Trust::Full => says.unwrap_or(!own && !apart()),
                // 專輯資料夾直接放在最上層的只對得上兩段，路徑裡寫了這位演出者就夠
                Trust::Name if says == Some(true) && !apart() => true,
                _ if other.artist == Some(false) || says == Some(false) || own => false,
                Trust::Name => true,
                Trust::Weak => other.album && other.other,
            };
            if agree && enough {
                return Hit::Sure(t.id);
            }
            first = Some(at);
        }
        let mut keys = vec![key(&r.title)];
        // 「99 Luftballons」開頭的數字可能是歌名
        if !name.is_empty() && r.title == numbered(name).2 {
            keys.push(key(name));
        }
        keys.retain(|k| !k.is_empty());
        keys.dedup();
        let mut all: Vec<Match> = keys.iter().filter_map(|k| self.titles.get(k)).flatten().filter(|i| !r.not.contains(&self.tracks[**i as usize].id)).map(|i| self.compare(&want, *i)).collect();
        let mut fit = all.iter().filter(|m| !m.clash);
        if let (Some(m), None, None) = (fit.next(), fit.next(), first) {
            let t = &self.tracks[m.at as usize];
            let artist = m.artist == Some(true);
            if m.album && (artist || m.other && !own && self.owner(m.at, &r.path) != Some(false)) || artist && t.exact == want.exact {
                return Hit::Sure(t.id);
            }
        }
        // 其他版本只供選擇，永遠排在同名的後面
        let seen: HashSet<u32> = all.iter().map(|m| m.at).chain(first).collect();
        let near = key(base(&r.title));
        if !near.is_empty() {
            all.extend(self.bases.get(&near).into_iter().flatten().filter(|i| !seen.contains(i)).map(|i| { let mut m = self.compare(&want, *i); m.score -= 6; m }));
        }
        // 讀音相同的只供選擇：不同的歌常常讀起來一樣
        let sound = crate::romaji::key(&r.title);
        if let Some(list) = self.read.get(&sound).filter(|_| sound.len() >= 2) {
            let seen: HashSet<u32> = all.iter().map(|m| m.at).chain(first).collect();
            all.extend(list.iter().filter(|i| !seen.contains(i)).map(|i| { let mut m = self.compare(&want, *i); m.score -= 3; m }));
        }
        all.retain(|m| Some(m.at) != first);
        all.sort_by_key(|m| (-m.score, m.at));
        let mut out: Vec<i64> = first.into_iter().chain(all.iter().map(|m| m.at)).take(8).map(|i| self.tracks[i as usize].id).collect();
        if out.is_empty() {
            // 只有檔名相同
            if let Some([one]) = tail(&flat(&r.path), 1).and_then(|f| self.files.get(f)).map(Vec::as_slice) {
                out.push(self.tracks[*one as usize].id);
            }
        }
        if out.is_empty() { Hit::None } else { Hit::Maybe(out) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library as lib;
    use serde_json::{json, Value};
    use std::io::Write;
    use std::time::{Duration, Instant};

    const HEAD: [&str; 13] = ["Album Artist", "Album", "Disc#", "Track#", "Title", "Track Artist(s)", "Composer(s)", "External Id", "Source", "Is Dup?", "Is Hidden?", "Tags", "Path"];

    fn zip(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut out, mut dir) = (Vec::new(), Vec::new());
        for (name, body) in parts {
            let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(body).unwrap();
            let z = z.finish().unwrap();
            let at = out.len() as u32;
            let mut common = vec![20, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            common.extend((z.len() as u32).to_le_bytes());
            common.extend((body.len() as u32).to_le_bytes());
            common.extend((name.len() as u16).to_le_bytes());
            common.extend([0, 0]);
            out.extend(b"PK\x03\x04");
            out.extend(&common);
            out.extend(name.as_bytes());
            out.extend(&z);
            dir.extend(b"PK\x01\x02\x14\x00");
            dir.extend(&common);
            dir.extend([0; 10]);
            dir.extend(at.to_le_bytes());
            dir.extend(name.as_bytes());
        }
        let (at, n) = (out.len() as u32, parts.len() as u16);
        out.extend(&dir);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend([n.to_le_bytes(), n.to_le_bytes()].concat());
        out.extend((dir.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    fn esc(s: &str) -> String {
        s.replace('&', "&amp;").replace('<', "&lt;")
    }

    fn cell_ref(r: usize, c: usize) -> String {
        format!("{}{}", (b'A' + c as u8) as char, r + 1)
    }

    fn sheet_xml(rows: &[Vec<&str>]) -> String {
        let rows: String = rows.iter().enumerate().map(|(r, row)| {
            let cells: String = row.iter().enumerate().filter(|c| !c.1.is_empty()).map(|(c, v)| match v.parse::<f64>() {
                Ok(_) => format!(r#"<c r="{}"><v>{v}</v></c>"#, cell_ref(r, c)),
                Err(_) => format!(r#"<c r="{}" t="inlineStr"><is><t>{}</t></is></c>"#, cell_ref(r, c), esc(v)),
            }).collect();
            format!(r#"<row r="{}">{cells}</row>"#, r + 1)
        }).collect();
        format!(r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>"#)
    }

    fn book(rows: &[Vec<&str>]) -> Vec<u8> {
        zip(&[("[Content_Types].xml", b"<Types/>"), ("xl/worksheets/sheet1.xml", sheet_xml(rows).as_bytes())])
    }

    fn old_xls(rows: &[Vec<&str>]) -> String {
        let rows: String = rows.iter().map(|row| {
            let cells: String = row.iter().enumerate().filter(|c| !c.1.is_empty()).map(|(c, v)| format!(r#"<Cell ss:Index="{}"><Data ss:Type="String">{}</Data></Cell>"#, c + 1, esc(v))).collect();
            format!("<Row>{cells}</Row>")
        }).collect();
        format!(r#"<?xml version="1.0"?><?mso-application progid="Excel.Sheet"?><Workbook xmlns="urn:schemas-microsoft-com:office:spreadsheet" xmlns:ss="urn:schemas-microsoft-com:office:spreadsheet"><Worksheet ss:Name="Tracks"><Table>{rows}</Table></Worksheet></Workbook>"#)
    }

    fn sample() -> Vec<Vec<&'static str>> {
        vec![HEAD.to_vec(),
            vec!["歌者甲", "星 & 月", "1", "2", "夜明け", "歌者甲 / 歌者乙", "作者", "mb:1", "Local", "no", "no", "甲標籤", "/mnt/RoonStorage_0123abcd/Music/歌者甲/星 & 月/02 夜明け.flac"],
            vec!["歌者丙", "雲", "", "1234567", "風", "", "", "", "Tidal", "no", "no"]]
    }

    fn none() -> Books {
        Books::default()
    }

    struct Song<'a>(&'a str, Value);

    fn books(list: &[Song]) -> (Books, Connection) {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for Song(path, t) in list {
            let mut tags = json!({"ok": true, "dur": 200.0, "disc": 1});
            tags.as_object_mut().unwrap().extend(t.as_object().unwrap().clone());
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (path, tags.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        (Books::load(&db).unwrap(), db)
    }

    fn song<'a>(path: &'a str, title: &str, album: &str, artist: &str, no: i64) -> Song<'a> {
        Song(path, json!({"title": title, "album": album, "artist": [artist], "track": no}))
    }

    fn id(db: &Connection, path: &str) -> i64 {
        db.query_row("SELECT id FROM tracks WHERE path=?", [path], |r| r.get(0)).unwrap()
    }

    fn row(title: &str, album: &str, artist: &str) -> Row {
        Row { title: title.into(), album: album.into(), artist: artist.into(), ..Row::default() }
    }

    fn at(path: &str) -> Row {
        let mut r = m3u(path).unwrap().1.remove(0);
        r.title = numbered(stem(path)).2.into();
        r
    }

    // ---- 讀檔 ----

    #[test]
    fn roon_excel_old_and_new() {
        for (data, format) in [(book(&sample()), "xlsx"), (old_xls(&sample()).into_bytes(), "xls")] {
            // 副檔名寫錯也不影響
            let f = read(r"C:\下載\我的清單.xls", &data, &none()).unwrap();
            assert_eq!((f.title.as_str(), f.format, f.rows.len()), ("我的清單", format, 2));
            assert_eq!(f.rows[0], Row { path: "/mnt/RoonStorage_0123abcd/Music/歌者甲/星 & 月/02 夜明け.flac".into(), title: "夜明け".into(), artist: "歌者甲 / 歌者乙".into(),
                album: "星 & 月".into(), album_artist: "歌者甲".into(), disc: Some(1), no: Some(2), source: "Local".into(), ..Row::default() });
            assert_eq!((&*f.rows[1].title, &*f.rows[1].path, f.rows[1].no, &*f.rows[1].source), ("風", "", None, "Tidal"), "太大的曲號不採用");
        }
    }

    #[test]
    fn columns_follow_their_names() {
        let f = read("a.xlsx", &book(&[vec!["匯出時間", "2026"], vec!["Path", "", "Title"], vec!["/a/b/c.flac", "x", "曲"], vec!["", "", ""], vec!["", "只有這格"]]), &none()).unwrap();
        assert_eq!(f.rows, [Row { path: "/a/b/c.flac".into(), title: "曲".into(), ..Row::default() }]);
        // 專輯匯出沒有歌曲
        let e = read("a.xlsx", &book(&[vec!["Album Artist", "Title", "Version", "Type", "Track Count"], vec!["甲", "專輯", "", "", "10"]]), &none()).unwrap_err();
        assert!(e.contains("專輯清單"), "{e}");
        assert!(read("a.xlsx", &book(&[vec!["姓名", "電話"], vec!["甲", "1"]]), &none()).is_err());
        assert!(read("a.xlsx", &book(&[HEAD.to_vec()]), &none()).unwrap_err().contains("沒有歌曲"));
    }

    #[test]
    fn shared_strings_rich_text_and_other_sheets() {
        let strings = r#"<sst><si><t>Title</t></si><si><t>Album</t></si><si><r><t>夜</t></r><r><rPr/><t xml:space="preserve">明け </t></r><rPh sb="0" eb="1"><t>ヨア</t></rPh></si><si><t>A&amp;B &#x661F;&nope;</t></si></sst>"#;
        let two = r#"<worksheet><sheetData><row><c t="s"><v>0</v></c><c t="s"><v>1</v></c></row><row><c t="s"><v>2</v></c><c t="s"><v>3</v></c></row><row><c t="s"><v>999</v></c><c t="e"><v>#N/A</v></c><c r="ZZZZZZ9" t="s"><v>2</v></c></row></sheetData></worksheet>"#;
        let data = zip(&[("xl/worksheets/sheet1.xml", sheet_xml(&[vec!["封面"]]).as_bytes()), ("xl/worksheets/sheet2.xml", two.as_bytes()), ("xl/sharedStrings.xml", strings.as_bytes())]);
        assert_eq!(read("a", &data, &none()).unwrap().rows, [row("夜明け", "A&B 星", "")]);
    }

    #[test]
    fn soundiiz_csv() {
        let text = "\u{feff}title;artist;album;isrc\r\n夜明け;\"歌者甲; 歌者乙\";\"他說 \"\"好\"\"\";JP1\r\n7\" Mix;丙;雲;\r\n\"兩\n行\";丁;;\r\n";
        let f = read("清單.csv", text.as_bytes(), &none()).unwrap();
        assert_eq!((f.format, f.rows), ("csv", vec![row("夜明け", "他說 \"好\"", "歌者甲; 歌者乙"), row("7\" Mix", "雲", "丙"), row("兩 行", "", "丁")]));
        assert_eq!(read("a.csv", b"artist,title\na,b", &none()).unwrap().rows, [row("b", "", "a")]);
        assert_eq!(read("a.txt", b"Title\tAlbum\na\tb\n", &none()).unwrap().rows, [row("a", "b", "")]);
        assert!(read("a.csv", b"title;artist\na;\"b\nc;d", &none()).is_err(), "引號沒有收尾，後面的歌不能無聲消失");
    }

    #[test]
    fn m3u_lines() {
        let text = "#EXTM3U\n#PLAYLIST:夏の歌\n#EXTINF:241,歌者甲 - 夜明け - 前奏\nD:\\音樂\\甲\\雲\\01 夜明け.flac\n\n#EXTINF:-1,\n../歌者乙/雲/Disc 2/1-02 風.flac\n#EXTINF:nan,x\nfile:///D:/a%20b/%E9%A2%A8.flac\nfile://nas/share/a.flac\n#EXTINF:5,電台\nhttps://example.invalid/live?token=1\nhttp://example.invalid/x?token=1\n";
        let f = read("a.m3u8", text.as_bytes(), &none()).unwrap();
        assert_eq!((f.title.as_str(), f.format, f.rows.len()), ("夏の歌", "m3u", 6));
        assert_eq!(f.rows[0], Row { path: r"D:\音樂\甲\雲\01 夜明け.flac".into(), title: "夜明け - 前奏".into(), artist: "歌者甲".into(), album: "雲".into(), no: Some(1), dur: Some(241.0), ..Row::default() });
        assert_eq!(f.rows[1], Row { path: "../歌者乙/雲/Disc 2/1-02 風.flac".into(), title: "風".into(), album: "雲".into(), album_artist: "歌者乙".into(), disc: Some(1), no: Some(2), ..Row::default() });
        assert_eq!((&*f.rows[2].path, f.rows[2].dur), ("D:/a b/風.flac", None));
        assert_eq!(f.rows[3].path, "//nas/share/a.flac");
        assert_eq!((&*f.rows[4].source, &*f.rows[4].title, &*f.rows[4].path), ("stream", "電台", ""));
        assert_eq!(f.rows[5].title, "http://example.invalid/x", "網址裡的權杖不留");
        for bad in ["買牛奶\n繳電費\n", "", "<playlist xmlns=\"http://xspf.org/ns/0/\"></playlist>"] {
            assert!(read("a.m3u", bad.as_bytes(), &none()).is_err(), "{bad}");
        }
        assert_eq!(numbered("7th Heaven"), (None, None, "7th Heaven"));
        assert_eq!(numbered("02. 風"), (None, Some(2), "風"));
    }

    #[test]
    fn old_encodings() {
        let (b, _db) = books(&[song("/m/花澤/恋愛サーキュレーション.flac", "恋愛サーキュレーション", "物語", "花澤香菜", 1), song("/m/周/稻香.mp3", "稻香", "魔杰座", "周杰倫", 1), song("/m/zh/发如雪.mp3", "发如雪", "十一月的萧邦", "周", 1)]);
        for (enc, path) in [(SHIFT_JIS, r"D:\花澤\恋愛サーキュレーション.flac"), (BIG5, r"D:\周\稻香.mp3"), (GBK, r"D:\zh\发如雪.mp3")] {
            let (data, _, bad) = enc.encode(path);
            assert!(!bad);
            let r = read("a.m3u", &data, &b).unwrap().rows.remove(0);
            assert_eq!(r.path, path, "{}", enc.name());
            assert!(matches!(b.find(&r), Hit::Sure(_)));
        }
        for le in [true, false] {
            for bom in [true, false] {
                let text = if bom { "\u{feff}a/风.flac\n" } else { "a/风.flac\n" };
                let data: Vec<u8> = text.encode_utf16().flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() }).collect();
                assert_eq!(read("a.m3u", &data, &b).unwrap().rows[0].path, "a/风.flac");
            }
        }
        assert_eq!(read("a.m3u", b"Caf\xe9 .mp3", &b).unwrap().rows[0].path, "Café .mp3");
    }

    /// 音樂庫裡一首都沒有也要照原本的編碼讀，不能一律當成日文；有的話，英文歌名在哪一種編碼都一樣，不能當成證據。
    #[test]
    fn old_encodings_without_help() {
        use encoding_rs::{EUC_JP, EUC_KR};
        let (b, _db) = books(&[song("/m/林原/01.flac", "Shining Girl", "bertemu", "林原めぐみ", 1), song("/m/周/02.flac", "反方向的鐘", "Jay", "周杰倫", 2)]);
        let discs = [
            (SHIFT_JIS, [("Shining Girl", "林原めぐみ", "bertemu"), ("プラチナ", "坂本真綾", "ハチポチ")]),
            (BIG5, [("印地安老斑鳩", "周杰倫", "Jay"), ("戀人未滿", "女朋友", "遺失的心跳")]),
            (GBK, [("蓝莲花", "许巍", "时光漫步"), ("那些花儿", "朴树", "我去2000年")]),
            (EUC_KR, [("좋은 날", "아이유", "REAL"), ("거짓말", "빅뱅", "Always")]),
            (EUC_JP, [("残酷な天使のテーゼ", "高橋洋子", "残酷な天使のテーゼ"), ("となりのトトロ", "井上あずみ", "となりのトトロ")]),
            (WINDOWS_1252, [("Hoppípolla", "Sigur Rós", "Takk..."), ("Der Hölle Rache", "Mozart", "Die Zauberflöte")]),
        ];
        let mut wrong = Vec::new();
        for (enc, songs) in discs {
            let csv = songs.iter().fold("title;artist;album;isrc\r\n".to_string(), |s, (t, a, l)| s + &format!("{t};{a};{l};\r\n"));
            let m3u = songs.iter().fold("#EXTM3U\r\n".to_string(), |s, (t, a, l)| s + &format!("#EXTINF:200,{a} - {t}\r\nD:\\Music\\{a}\\{l}\\01 {t}.flac\r\n"));
            for (name, text) in [("a.csv", csv), ("a.m3u", m3u)] {
                let (data, _, bad) = enc.encode(&text);
                assert!(!bad);
                for (help, b) in [("沒有", &none()), ("有兩首", &b)] {
                    let rows = read(name, &data, b).map(|f| f.rows).unwrap_or_default();
                    let got: Vec<_> = rows.iter().map(|r| (r.title.as_str(), r.artist.as_str(), r.album.as_str())).collect();
                    if got != songs {
                        wrong.push(format!("{} {name}，音樂庫{help}：{got:?}", enc.name()));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    // ---- 惡意檔案 ----

    #[test]
    fn hostile_files_are_refused() {
        let bad = |data: &[u8]| {
            let start = Instant::now();
            let r = read("a", data, &none());
            assert!(start.elapsed() < Duration::from_secs(20));
            r.unwrap_err()
        };
        assert_eq!(bad(&vec![b'a'; MAX_FILE + 1]), TOO_BIG);
        assert!(bad(b"\xd0\xcf\x11\xe0\xa1\xb1").contains(".xlsx"));
        // 壓縮炸彈：130 MB 的空白
        let bomb = vec![b' '; MAX_PART + 10];
        assert_eq!(bad(&zip(&[("xl/worksheets/sheet1.xml", &bomb)])), TOO_BIG);
        let head = r#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY a "aaaa"><!ENTITY b "&a;&a;">]><Workbook xmlns="urn:schemas-microsoft-com:office:spreadsheet">&b;</Workbook>"#;
        assert_eq!(bad(head.as_bytes()), BROKEN);
        let deep = format!(r#"<Workbook xmlns="urn:schemas-microsoft-com:office:spreadsheet">{}"#, "<a>".repeat(1_000_000));
        assert_eq!(bad(deep.as_bytes()), BROKEN);
        // 位置、大小說謊
        let good = book(&sample());
        let dir = good.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        for field in [20, 28, 30, 42] {
            let mut x = good.clone();
            // 第二個項目才是工作表
            let second = dir + 46 + "[Content_Types].xml".len();
            for d in [dir, second] {
                x[d + field] = 0xff;
                x[d + field + 1] = 0xff;
            }
            bad(&x);
        }
        for cut in [4, good.len() / 2, good.len() - 10] {
            bad(&good[..cut]);
        }
        // 太多列
        let many = "a.flac\n".repeat(MAX_ROWS + 1);
        assert!(bad(many.as_bytes()).contains("10 萬"));
    }

    #[test]
    fn huge_cells_and_control_characters() {
        let long = "長".repeat(200_000);
        let r = read("a.xlsx", &book(&[vec!["Title", "Album"], vec![&long, "a\u{7}b"]]), &none()).unwrap().rows.remove(0);
        assert_eq!((r.title.chars().count(), &*r.album), (MAX_CELL, "ab"));
        let r = read("a.m3u", format!("xy\0/{long}.flac\n#EXTINF:1e999,\n#EXTINF:inf,a\nb.flac").as_bytes(), &none()).unwrap();
        assert!(!r.rows[0].path.contains('\0') && r.rows[0].path.chars().count() <= MAX_CELL && r.rows[1].dur.is_none());
        let _ = none().find(&r.rows[0]);
        // 同一個長字串引用很多次，全部加起來也有上限
        let strings = format!("<sst><si><t>Title</t></si><si><t>Path</t></si><si><t>{}</t></si></sst>", "字".repeat(MAX_CELL));
        let rows = "<row><c t=\"s\"><v>2</v></c><c t=\"s\"><v>2</v></c></row>".repeat(20_000);
        let s = format!(r#"<worksheet><sheetData><row><c t="s"><v>0</v></c><c t="s"><v>1</v></c></row>{rows}</sheetData></worksheet>"#);
        assert_eq!(read("a", &zip(&[("xl/sharedStrings.xml", strings.as_bytes()), ("xl/worksheets/sheet1.xml", s.as_bytes())]), &none()).unwrap_err(), TOO_BIG);
    }

    /// 隨機改壞、截斷正常的檔案：可以拒絕，不能當掉或卡住。
    #[test]
    fn mutated_files_never_panic() {
        let (b, _db) = books(&[song("/m/甲/星/02 夜明け.flac", "夜明け", "星", "歌者甲", 2)]);
        let stored = {
            // 不壓縮的版本，改壞時才會碰到 XML
            let mut z = zip(&[]);
            let (name, body) = ("xl/worksheets/sheet1.xml", sheet_xml(&sample()));
            let mut common = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            common.extend([(body.len() as u32).to_le_bytes(), (body.len() as u32).to_le_bytes()].concat());
            common.extend([name.len() as u8, 0, 0, 0]);
            let first = [b"PK\x03\x04".as_slice(), &common, name.as_bytes(), body.as_bytes()].concat();
            let dir = [b"PK\x01\x02\x14\x00".as_slice(), &common, &[0; 14], name.as_bytes()].concat();
            z[10] = 1;
            z[12..16].copy_from_slice(&(dir.len() as u32).to_le_bytes());
            z[16..20].copy_from_slice(&(first.len() as u32).to_le_bytes());
            [first, dir, z].concat()
        };
        assert_eq!(read("a", &stored, &b).unwrap().rows.len(), 2);
        let seeds = [book(&sample()), stored, old_xls(&sample()).into_bytes(), "title;artist;album\n夜明け;\"甲\";星\n".into(), "#EXTM3U\n#EXTINF:1,甲 - 夜明け\n../甲/星/02 夜明け.flac\nfile:///%E9%A2%A8.flac\n".into()];
        let mut rng = fastrand::Rng::with_seed(7);
        let start = Instant::now();
        for i in 0..20_000 {
            let mut x = seeds[i % seeds.len()].clone();
            for _ in 0..rng.usize(1..6) {
                let k = rng.usize(..x.len());
                match rng.u8(..4) {
                    0 => x[k] = rng.u8(..),
                    1 => x[k] ^= 1 << rng.u8(..8),
                    2 => x.truncate(k.max(1)),
                    _ => { let part = x[k..(k + rng.usize(1..40)).min(x.len())].to_vec(); x.splice(k..k, part); }
                }
            }
            if let Ok(f) = read("a", &x, &b) {
                for r in &f.rows {
                    b.find(r);
                }
            }
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", start.elapsed());
    }

    // ---- 比對 ----

    #[test]
    fn paths_match_across_machines() {
        let (b, db) = books(&[song("/音樂/甲/星/02 夜明け.flac", "夜明け", "星", "歌者甲", 2), song("/音樂/乙/BEST/01.flac", "風", "BEST", "歌者乙", 1), song("/音樂/丙/雲/Disc 1/01 空.flac", "空", "雲", "歌者丙", 1), song("/音樂/丙/雲/Disc 2/01 空.flac", "空", "雲", "歌者丙", 1),
            song("/音樂/丁/ガール/01 が.flac", "が", "ガール", "歌者丁", 1)]);
        let hit = |p: &str| b.find(&at(p));
        let sure = |p: &str| Hit::Sure(id(&db, p));
        for p in ["/音樂/甲/星/02 夜明け.flac", r"D:\音樂\甲\星\02 夜明け.FLAC", "/mnt/RoonStorage_00ff/甲/星/02 夜明け.flac", "../甲/星/02 夜明け.flac", "/別處/星/02 夜明け.flac"] {
            assert_eq!(hit(p), sure("/音樂/甲/星/02 夜明け.flac"), "{p}");
        }
        assert_eq!(hit("/x/丙/雲/Disc 2/01 空.flac"), sure("/音樂/丙/雲/Disc 2/01 空.flac"));
        // macOS 把濁音拆開寫
        assert_eq!(hit(&"/x/丁/ガール/01 が.flac".nfd().collect::<String>()), sure("/音樂/丁/ガール/01 が.flac"));
        // 「BEST/01」誰都有，只憑這樣不能確定
        assert_eq!(hit("/別人/BEST/01.flac"), Hit::Maybe(vec![id(&db, "/音樂/乙/BEST/01.flac")]));
        assert_eq!(hit("/x/乙/BEST/01.flac"), sure("/音樂/乙/BEST/01.flac"));
        assert_eq!(hit("/沒有/這首/歌.flac"), Hit::None);
        // 路徑對得上，歌名卻完全不同：檔案可能換過了
        let r = Row { title: "別的歌".into(), ..at("/音樂/甲/星/02 夜明け.flac") };
        assert_eq!(b.find(&r), Hit::Maybe(vec![id(&db, "/音樂/甲/星/02 夜明け.flac")]));
        // M3U 的顯示文字拆法不同不算矛盾
        let r = Row { title: "甲 - 夜明け".into(), artist: "歌者".into(), ..at("/音樂/甲/星/02 夜明け.flac") };
        assert_eq!(b.find(&r), sure("/音樂/甲/星/02 夜明け.flac"));
        // Roon 匯出時改過檔名
        let r = read("a.m3u", "../歌者甲/星/1-02 夜明け.flac".as_bytes(), &b).unwrap().rows.remove(0);
        assert_eq!(b.find(&r), sure("/音樂/甲/星/02 夜明け.flac"));
        assert_eq!(b.find(&Row { path: "../../../../etc/passwd".into(), ..Row::default() }), Hit::None);
    }

    #[test]
    fn text_needs_enough_evidence() {
        let (b, db) = books(&[song("/a/1.flac", "Hello", "World", "歌者甲", 1), Song("/a/2.flac", json!({"title": "夜明け", "album": "星", "artist": ["星奈 (CV. 聲優甲)", "聲優乙"], "track": 2})), song("/a/3.flac", "恋 (TV Size)", "ドラマ", "歌者丙", 1)]);
        let sure = |p: &str| Hit::Sure(id(&db, p));
        assert_eq!(b.find(&row("Hello", "World", "歌者甲")), sure("/a/1.flac"));
        assert_eq!(b.find(&row("Hello", "", "歌者甲")), sure("/a/1.flac"));
        assert_eq!(b.find(&Row { no: Some(1), ..row("HELLO", "world", "") }), sure("/a/1.flac"), "大小寫不同，但專輯和曲號都對");
        for r in [row("Hello", "", ""), row("Hello", "World", ""), row("HELLO", "", "歌者甲"), row("Hello", "World", "別人"), row("Hello", "別張", "歌者甲"), Row { no: Some(9), ..row("Hello", "World", "歌者甲") }, Row { dur: Some(300.0), ..row("Hello", "World", "歌者甲") }] {
            assert_eq!(b.find(&r), Hit::Maybe(vec![id(&db, "/a/1.flac")]), "{r:?}");
        }
        assert_eq!(b.find(&Row { dur: Some(201.9), ..row("Hello", "World", "") }), sure("/a/1.flac"));
        for who in ["聲優甲", "聲優乙 / 別人", "星奈", "星奈(CV.聲優甲)"] {
            assert_eq!(b.find(&row("夜明け", "星", who)), sure("/a/2.flac"), "{who}");
        }
        assert_eq!(b.find(&row("恋", "ドラマ", "歌者丙")), Hit::Maybe(vec![id(&db, "/a/3.flac")]), "別的版本要讓使用者決定");
        assert_eq!(b.find(&row("沒有的歌", "World", "歌者甲")), Hit::None);
        assert_eq!(b.find(&Row::default()), Hit::None);
    }

    #[test]
    fn same_named_songs() {
        let (b, db) = books(&[song("/單曲/恋.flac", "恋", "恋", "歌者甲", 1), song("/精選/恋.flac", "恋", "BEST", "歌者甲", 5), song("/別人/恋.flac", "恋", "別人的專輯", "歌者乙", 1), song("/mp3/恋.mp3", "恋", "BEST", "歌者甲", 5)]);
        let i = |p: &str| id(&db, p);
        assert_eq!(b.find(&row("恋", "恋", "歌者甲")), Hit::Sure(i("/單曲/恋.flac")));
        assert_eq!(b.find(&row("恋", "", "歌者乙")), Hit::Sure(i("/別人/恋.flac")));
        // 兩份檔案、兩張專輯都說得通
        let Hit::Maybe(two) = b.find(&row("恋", "BEST", "歌者甲")) else { panic!() };
        assert_eq!(two[..2], [i("/精選/恋.flac"), i("/mp3/恋.mp3")]);
        let Hit::Maybe(all) = b.find(&row("恋", "", "歌者甲")) else { panic!() };
        assert!(all.len() == 4 && all[3] == i("/別人/恋.flac"));
        let many: Vec<String> = (0..30).map(|n| format!("/{n}/a.flac")).collect();
        let list: Vec<Song> = many.iter().enumerate().map(|(n, p)| song(p, "Intro", &format!("專輯{n}"), &format!("人{n}"), 1)).collect();
        assert!(matches!(books(&list).0.find(&row("Intro", "", "")), Hit::Maybe(v) if v.len() == 8));
    }

    #[test]
    fn large_library_is_quick() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        let tx = db.transaction().unwrap();
        for i in 0..50_000 {
            let t = json!({"ok": true, "title": if i % 10 == 0 { "Intro".to_string() } else { format!("曲{i}") }, "album": format!("專輯{}", i / 12), "artist": [format!("歌者{}", i % 3000)], "track": i % 12 + 1, "dur": 200});
            tx.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/音樂/{}/{i:05}.flac", i / 12), t.to_string())).unwrap();
        }
        tx.commit().unwrap();
        lib::rebuild(&mut db, &[]).unwrap();
        let start = Instant::now();
        let b = Books::load(&db).unwrap();
        let loaded = start.elapsed();
        let start = Instant::now();
        let sure = (0..10_000).filter(|i| b.find(&Row { no: Some(i % 12 + 1), ..row(&if i % 10 == 0 { "Intro".to_string() } else { format!("曲{i}") }, &format!("專輯{}", i / 12), &format!("歌者{}", i % 3000)) }) != Hit::None).count();
        println!("載入 {loaded:?}，一萬列 {:?}", start.elapsed());
        assert_eq!(sure, 10_000);
        assert!(loaded < Duration::from_secs(4) && start.elapsed() < Duration::from_secs(6), "{loaded:?} {:?}", start.elapsed());
    }

    // ---- 搬家：歌名被換成羅馬字、同一份清單匯出兩種 ----

    #[test]
    fn the_same_file_is_certain_whatever_the_title() {
        let (b, db) = books(&[song("/D:/SONGS/歌手/盤/01 夜に駆ける.flac", "夜に駆ける", "盤", "歌手", 1), song("/D:/SONGS/歌手/盤/02 ひかり.flac", "ひかり", "盤", "歌手", 2), song("/D:/SONGS/別/盤/02 光.flac", "ヒカリ", "別盤", "別", 2)]);
        let mut r = row("Yoru ni Kakeru", "Ban", "Kashu");
        r.path = r"D:\SONGS\歌手\盤\01 夜に駆ける.flac".into();
        assert_eq!(b.find(&r), Hit::Sure(id(&db, "/D:/SONGS/歌手/盤/01 夜に駆ける.flac")));
        // 只有讀音相同：給人選，不替人決定
        let Hit::Maybe(l) = b.find(&row("Hikari", "Ban", "Kashu")) else { panic!() };
        assert_eq!(l.len(), 2);
        assert_eq!(b.find(&row("Kaze", "Ban", "Kashu")), Hit::None);
    }

    #[test]
    fn joins_the_two_exports_of_one_list() {
        let read = |n: &str, d: &[u8]| read(n, d, &none()).unwrap();
        let line = |t: &'static str, p: &'static str| { let mut r = vec!["甲", "盤", "1", "1", t, "甲"]; r.extend([""; 6]); r.push(p); r };
        let excel = read("a.xlsx", &book(&[HEAD.to_vec(), line("一", "/一.flac"), line("二", "/二.flac"), line("二", "/二.flac")]));
        let mut csv = read("a.csv", "Album Artist,Album,Disc#,Track#,Title,Track Artist(s)\n甲,盤,1,1,二,甲\n甲,盤,1,1,一,甲\n甲,盤,1,1,二,甲\n".as_bytes());
        assert!(join(&mut csv, &excel));
        assert_eq!(csv.rows.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["/二.flac", "/一.flac", "/二.flac"]);
        let mut other = read("a.csv", "Album Artist,Album,Disc#,Track#,Title,Track Artist(s)\n甲,盤,1,1,二,甲\n甲,盤,1,1,一,甲\n甲,盤,1,1,三,甲\n".as_bytes());
        assert!(!join(&mut other, &excel) && other.rows[0].path.is_empty());
    }

    /// Roon 真正的兩種匯出：Soundiiz 的 CSV 只有四欄，Excel 有 13 欄；演出者的寫法與順序都可能不同。
    #[test]
    fn joins_a_soundiiz_csv_with_its_excel() {
        let read = |n: &str, d: &[u8]| read(n, d, &none()).unwrap();
        let line = |who: &'static str, album: &'static str, no: &'static str, title: &'static str, by: &'static str, path: &'static str| vec![who, album, "1", no, title, by, "", "", if path.is_empty() { "Tidal" } else { "Local" }, "no", "no", "", path];
        let excel = read("a.xlsx", &book(&[HEAD.to_vec(),
            line("Various Artists", "合輯", "1", "夜明け", "星奈 (CV. 聲優甲) / 歌者乙", "/一.flac"), line("David Bowie", "\"Heroes\"", "3", "\"Heroes\"", "David Bowie", "/三.flac"),
            line("歌者丙", "雲; 雨", "2", "A; B", "歌者丙", "/二.flac"), line("歌者丙", "雲; 雨", "2", "A; B", "歌者丙", "/二.flac"), line("歌者丁", "風", "1", "海", "歌者丁", "")]));
        let text = "title;artist;album;isrc\r\n\"A, B\";歌者丙;\"雲; 雨\";JP1\r\n海;歌者丁;風;\r\n\"\"\"Heroes\"\"\";David Bowie;\"\"\"Heroes\"\"\";GB1\r\n\"A; B\";歌者丙;\"雲; 雨\";JP1\r\n夜明け;聲優甲;合輯;\r\n";
        let mut csv = read("a.csv", text.as_bytes());
        assert!(join(&mut csv, &excel));
        assert_eq!(csv.rows.iter().map(|r| (r.title.as_str(), r.path.as_str(), r.no)).collect::<Vec<_>>(),
            [("A; B", "/二.flac", Some(2)), ("海", "", Some(1)), ("\"Heroes\"", "/三.flac", Some(3)), ("A; B", "/二.flac", Some(2)), ("夜明け", "/一.flac", Some(1))]);
        // 合好的再選到同一份 Excel 也一樣
        assert!(join(&mut csv, &excel) && csv.rows.len() == 5);
    }

    /// 兩張不同的清單，再像也不能合成一份。
    #[test]
    fn different_lists_are_never_joined() {
        let list = |format, rows: &[(&str, &str, &str)]| File { title: "a".into(), format, rows: rows.iter().map(|(t, a, w)| row(t, a, w)).collect() };
        let one = [("恋", "星", "甲"), ("恋", "星", "甲"), ("夢", "星", "甲"), ("Intro", "合輯", "乙")];
        assert!(join(&mut list("csv", &one), &list("xlsx", &one)));
        for (i, other) in [(2, ("夜", "星", "甲")), (2, ("夢 (Live)", "星", "甲")), (2, ("夢?", "星", "甲")), (2, ("夢", "月", "甲")), (2, ("夢", "星", "丙")), (1, ("夢", "星", "甲")), (3, ("Intro", "合輯", "丁"))] {
            let mut two = one;
            two[i] = other;
            for back in [false, true] {
                let mut excel = list("xlsx", &two);
                if back {
                    excel.rows.reverse();
                }
                let mut csv = list("csv", &one);
                assert!(!join(&mut csv, &excel) && csv.rows == list("csv", &one).rows, "{other:?}");
            }
        }
        assert!(!join(&mut list("csv", &one[..3]), &list("xlsx", &one)) && !join(&mut list("xlsx", &one), &list("xlsx", &one)));
    }

    /// 同一張專輯有兩首同名的歌：順序相同就各自對上，不同就分不出來，不能猜。
    #[test]
    fn songs_with_the_same_name_in_one_list() {
        let (b, db) = books(&[Song("/五月天/LIVE/CD1/01 Opening.flac", json!({"title": "Opening", "album": "LIVE", "artist": ["五月天"], "track": 1, "disc": 1}))]);
        let song = |title: &str, disc, path: &str| Row { disc: Some(disc), no: Some(1), path: path.into(), ..row(title, "LIVE", "五月天") };
        let (a, c, d) = (song("Opening", 1, "/x/五月天/LIVE/CD1/01 Opening.flac"), song("Opening", 2, "/x/五月天/LIVE/CD2/01 Opening.flac"), song("溫柔", 2, "/x/五月天/LIVE/CD2/02 溫柔.flac"));
        let twin = |r: &Row| Row { twin: true, ..r.clone() };
        let file = |format, rows: Vec<Row>| File { title: "a".into(), format, rows };
        let csv = || file("csv", vec![row("Opening", "LIVE", "五月天"), row("溫柔", "LIVE", "五月天"), row("Opening", "LIVE", "五月天")]);
        let mut f = csv();
        assert!(join(&mut f, &file("xlsx", vec![c.clone(), d.clone(), a.clone()])) && f.rows == [c.clone(), d.clone(), a.clone()]);
        // 順序不同：兩首都留著，照碟號排，記下先後不確定
        let mut f = csv();
        assert!(join(&mut f, &file("xlsx", vec![c.clone(), a.clone(), d.clone()])) && f.rows == [twin(&a), d, twin(&c)]);
        // 音樂庫裡只有其中一首，也不能兩列都當成它
        let id = id(&db, "/五月天/LIVE/CD1/01 Opening.flac");
        assert_eq!([b.find(&f.rows[0]), b.find(&f.rows[2])], [Hit::Sure(id), Hit::Maybe(vec![id])]);
    }

    /// 沒寫碟號、每片一個資料夾的套裝，排成一張之後看得出是第幾片：Roon 寫著第 2 片的不能說對不上，每一片都有的「序」也分得出來。
    #[test]
    fn discs_of_a_set_are_known() {
        let list: Vec<(String, String, i64)> = (1..=3).flat_map(|d| (1..=5).map(move |n| (format!("/歌者甲/星の箱 CD{d}/{n:02}.flac"), if n == 1 { "序".into() } else { format!("{}の歌{}", ["星", "海", "風"][d - 1], ["甲", "乙", "丙", "丁"][n - 2]) }, n as i64))).collect();
        let (mut b, db) = books(&list.iter().map(|(p, t, n)| Song(p, json!({"title": t, "album": "星の箱", "artist": ["歌者甲"], "albumartist": ["歌者甲"], "track": n, "dur": 100 + n * 31, "disc": null}))).collect::<Vec<_>>());
        assert_eq!(crate::discs::sets(&db).unwrap().len(), 1);
        b.alone = true; // 之後才加進來的歌也是這樣接
        let find = |title: &str, disc, no| b.find(&Row { disc: Some(disc), no: Some(no), ..row(title, "星の箱", "歌者甲") });
        let id = |p: &str| id(&db, &format!("/歌者甲/星の箱 {p}.flac"));
        assert_eq!([find("海の歌甲", 2, 2), find("海の歌甲", 3, 2)], [Hit::Sure(id("CD2/02")), Hit::Maybe(vec![id("CD2/02")])]);
        assert_eq!([1, 2, 3].map(|d| find("序", d, 1)), ["CD1/01", "CD2/01", "CD3/01"].map(|p| Hit::Sure(id(p))));
    }

    /// 不在音樂庫裡的歌（沒有複製過來、還沒掃描到），剛好有別人的同名專輯時不能當成確定；真的是同一首的仍然要認得。
    #[test]
    fn songs_that_are_not_here_are_never_certain() {
        let (_, db) = books(&[
            song("/D:/音樂/J-POP/milet/BEST/Disc 1/01 Overture.flac", "Overture", "BEST", "milet", 1), song("/D:/音樂/J-POP/Aqua Timez/BEST/01.flac", "Overture", "BEST", "Aqua Timez", 1),
            song("/D:/音樂/J-POP/平原綾香/Singles/Jupiter/01 Jupiter.flac", "Jupiter", "Jupiter", "平原綾香", 1), song("/D:/音樂/空の境界/Original Soundtrack/Disc 1/01 メインテーマ.flac", "メインテーマ", "Original Soundtrack", "梶浦由記", 1),
            song("/D:/音樂/聲優/花澤香菜/claire/03 眠るサカナ.flac", "眠るサカナ", "claire", "花澤香菜", 3), song("/D:/音樂/水樹奈々 - LIVE GAMES/Disc 1/01 Opening.flac", "Opening", "LIVE GAMES", "水樹奈々", 1),
            song("/D:/音樂/アニメ/空の境界/BD Vol.1/特典CD/01 予告.flac", "予告", "特典CD", "梶浦由記", 1), song("/D:/音樂/Classical/Karajan/Beethoven Symphony No. 5/01 I. Allegro.flac", "I. Allegro", "Symphony No. 5", "Beethoven", 1),
            Song("/D:/音樂/SPEED/RISE/RISE.flac|01", json!({"title": "RISE", "album": "RISE", "artist": ["SPEED"], "track": 1, "cue": [0, 7500]})), Song("/D:/音樂/SPEED/RISE/RISE.flac|02", json!({"title": "Sophisticated Girl", "album": "RISE", "artist": ["SPEED"], "track": 2, "cue": [7500, null]}))]);
        lib::kv_set(&db, "folders", &json!(["/D:/音樂"])).unwrap();
        let b = Books::load(&db).unwrap();
        let ask = |path: &str, title: &str, album: &str, who: &str, no: i64| b.find(&Row { path: path.into(), no: Some(no), disc: Some(1), ..row(title, album, who) });
        // 這份音樂庫是從別處複製來的一部分（E 槽），或匯出的檔案就在自己的資料夾底下、還沒掃描到（D 槽）
        for root in [r"E:\SONGS", r"D:\音樂"] {
            for (path, title, album, who) in [(r"J-POP\鬼束ちひろ\BEST\Disc 1\01 Overture.flac", "Overture", "BEST", "鬼束ちひろ"), (r"J-POP\倖田來未\BEST\01.flac", "Overture", "BEST", "倖田來未"),
                (r"J-POP\初音ミク\Singles\Jupiter\01 Jupiter.flac", "Jupiter", "Jupiter", "初音ミク"), (r"進撃の巨人\Original Soundtrack\Disc 1\01 メインテーマ.flac", "メインテーマ", "Original Soundtrack", "澤野弘之"),
                // 特典碟的資料夾名稱都一樣；資料夾寫了作曲者，但是另一位指揮的
                (r"アニメ\進撃の巨人\BD Vol.1\特典CD\01 予告.flac", "予告", "特典CD", "Hiroyuki Sawano"), (r"Classical\Kleiber\Beethoven Symphony No. 5\01 I. Allegro.flac", "I. Allegro", "Symphony No. 5", "Carlos Kleiber"),
                // 沒寫演出者的，看資料夾
                (r"J-POP\鬼束ちひろ\BEST\Disc 1\01 Overture.flac", "Overture", "BEST", ""), (r"J-POP\初音ミク\Singles\Jupiter\01 Jupiter.flac", "Jupiter", "Jupiter", ""),
                // Roon 不讀 CUE，整張是一首：檔名和其中一首同名，也不是那一首
                (r"SPEED\RISE\RISE.flac", "RISE", "RISE", "SPEED")] {
                let hit = ask(&format!(r"{root}\{path}"), title, album, who, 1);
                assert!(matches!(hit, Hit::Maybe(_)), "{root} {path} {who}：{hit:?}");
            }
            // 同一首：演出者換成羅馬字，靠資料夾認得
            for (path, title, album, who, no) in [(r"聲優\花澤香菜\claire\03 眠るサカナ.flac", "眠るサカナ", "claire", "Hanazawa Kana", 3), (r"新進\花澤香菜\claire\03 眠るサカナ.flac", "眠るサカナ", "claire", "", 3), (r"J-POP\milet\BEST\Disc 1\01 Overture.flac", "Overture", "BEST", "", 1), (r"下載\claire\03 眠るサカナ.flac", "眠るサカナ", "claire", "花澤香菜", 3),
                // 專輯資料夾直接放在最上層；特典碟連上一層都相同
                (r"水樹奈々 - LIVE GAMES\Disc 1\01 Opening.flac", "Opening", "LIVE GAMES", "Nana Mizuki", 1), (r"アニメ\空の境界\BD Vol.1\特典CD\01 予告.flac", "予告", "特典CD", "Yuki Kajiura", 1)] {
                let hit = ask(&format!(r"{root}\{path}"), title, album, who, no);
                assert!(matches!(hit, Hit::Sure(_)), "{root} {path} {who}：{hit:?}");
            }
        }
        // 自己的資料夾底下沒有這個檔案、又不知道是誰的，不能只憑專輯資料夾與檔名
        for (path, no) in [(r"D:\音樂\進撃の巨人\Original Soundtrack\Disc 1\01 メインテーマ.flac", 1), (r"D:\音樂\進撃の巨人\Original Soundtrack\01 メインテーマ.flac", 1)] {
            assert!(matches!(ask(path, "メインテーマ", "Original Soundtrack", "", no), Hit::Maybe(_)), "{path}");
        }
    }

    /// 固定的 200 首：寧可問，也不能配錯。
    #[test]
    fn two_hundred_songs_none_wrong() {
        let mut list = Vec::new();
        let name = |i: usize| format!("{}{}", ["ひかり", "Overture", "夜", "Stay", "空"][i % 5], ["", " (Instrumental)", " -Live-", "2", " feat. 乙"][i / 5 % 5]);
        let paths: Vec<String> = (0..200).map(|i| format!("/M/人{}/盤{}/{:02} {}.flac", i / 50, i / 25, i % 25 + 1, name(i % 25))).collect();
        for (i, p) in paths.iter().enumerate() {
            list.push(song(p, &name(i % 25), &format!("盤{}", i / 25), &format!("人{}", i / 50), i as i64 % 25 + 1));
        }
        let (b, db) = books(&list);
        let (mut sure, mut lost) = (0, 0);
        for (i, path) in paths.iter().enumerate() {
            let mut r = row(&name(i % 25), &format!("盤{}", i / 25), &format!("人{}", i / 50));
            match i % 4 {
                0 => r.no = Some(i as i64 % 25 + 1),
                1 => r.album = String::new(),
                2 => (r.title, r.path) = ("Romaji".into(), path.clone()),
                _ => (r.title, r.album) = (crate::romaji::key(&r.title), "Best".into()),
            }
            match b.find(&r) {
                Hit::Sure(x) => { assert_eq!(x, id(&db, path), "{r:?}"); sure += 1; }
                Hit::Maybe(_) => {}
                Hit::None => lost += 1,
            }
        }
        assert!(sure >= 80, "確定 {sure}，找不到 {lost}");
    }
}
