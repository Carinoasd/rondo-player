//! ID3v2.2、2.3、2.4 與 ID3v1，規則與 Python 版使用的 mutagen 相同。
use super::genres::GENRES;
use super::reader::{fail, Src, R};
use super::pics::{self, Pics};
use super::{clean, Raw};
use crate::charset;
use crate::text::{digit, is_space, strip};
use std::io::Read;

/// 判斷 2.4 的長度寫法時要認得的欄位；很多軟體把長度寫成一般整數。
const KNOWN: &str = "AENC APIC ASPI CHAP COMM COMR CTOC ENCR EQU2 ETCO GEOB GRID GRP1 IPLS LINK MCDI MLLT MVIN MVNM OWNE \
PCNT PCST POPM POSS PRIV RBUF RVA2 RVAD RVRB SEEK SIGN SYLT SYTC TALB TBPM TCAT TCMP TCOM TCON TCOP TDAT TDEN TDES TDLY TDOR \
TDRC TDRL TDTG TENC TEXT TFLT TGID TIME TIPL TIT1 TIT2 TIT3 TKEY TKWD TLAN TLEN TMCL TMED TMOO TOAL TOFN TOLY TOPE TORY TOWN \
TPE1 TPE2 TPE3 TPE4 TPOS TPRO TPUB TRCK TRDA TRSN TRSO TSIZ TSO2 TSOA TSOC TSOP TSOT TSRC TSSE TSST TXXX TYER UFID USER USLT \
WCOM WCOP WFED WOAF WOAR WOAS WORS WPAY WPUB WXXX";

const V22: &[(&str, &str)] = &[
    ("TT2", "TIT2"), ("TP1", "TPE1"), ("TAL", "TALB"), ("TP2", "TPE2"), ("TCM", "TCOM"), ("TXT", "TEXT"), ("TRK", "TRCK"),
    ("TPA", "TPOS"), ("TCO", "TCON"), ("TPB", "TPUB"), ("TRC", "TSRC"), ("TCR", "TCOP"), ("TXX", "TXXX"), ("TYE", "TYER"),
    ("TDA", "TDAT"), ("TIM", "TIME"), ("TOR", "TORY"), ("UFI", "UFID"), ("PIC", "APIC"), ("ULT", "USLT"),
    ("TST", "TSOT"), ("TSP", "TSOP"), ("TSA", "TSOA"), ("TS2", "TSO2"), ("TSC", "TSOC"),
];

const WANTED: &[&str] = &["TIT2", "TPE1", "TALB", "TPE2", "TCOM", "TEXT", "TRCK", "TPOS", "TCON", "TPUB", "TSRC", "TCOP", "TXXX",
                          "TDOR", "TDRC", "TYER", "TDAT", "TIME", "TORY", "UFID", "USLT", "TSOT", "TSOP", "TSOA", "TSO2", "TSOC"];

/// 一個標籤裡所有文字欄位合計的上限。
const MAX_TEXT: u64 = 4 << 20;
/// 欄位數與每個欄位的值的上限；正常檔案只有幾十個。
const MAX_FRAMES: usize = 1000;
const MAX_VALUES: usize = 500;

#[derive(Debug, Default)]
pub struct Id3 {
    frames: Vec<Frame>,
    /// 標籤佔用的長度，MP3 從這之後開始找聲音
    pub size: u64,
    /// 從檔尾的 ID3v1 補上的欄位
    pub tail: Vec<&'static str>,
}

#[derive(Debug)]
struct Frame {
    id: &'static str,
    /// TXXX 的名稱、USLT 的說明、UFID 的擁有者
    desc: String,
    text: Vec<String>,
    /// 標成 Latin-1；真正的編碼看整個標籤才知道，見 `recode`
    latin: bool,
}

/// 標籤內容可能在檔案裡，也可能已經解開放在記憶體。
enum Body<'a> {
    Mem(Vec<u8>),
    File(&'a mut Src, u64, u64),
}

impl Body<'_> {
    fn len(&self) -> u64 {
        match self {
            Body::Mem(v) => v.len() as u64,
            Body::File(_, _, n) => *n,
        }
    }

    fn get(&mut self, off: u64, n: u64) -> R<Vec<u8>> {
        let n = n.min(self.len().saturating_sub(off));
        match self {
            Body::Mem(v) => Ok(v.get(off as usize..(off + n) as usize).unwrap_or_default().to_vec()),
            Body::File(src, at, _) => src.at(*at + off, n),
        }
    }
}

pub fn padded(b: &[u8]) -> u32 {
    b.iter().fold(0, |n, x| n << 7 | (x & 0x7f) as u32)
}

fn unsynch(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        out.push(data[i]);
        if data[i] == 0xff {
            match data.get(i + 1) {
                Some(0) => i += 1,
                Some(x) if *x < 0xe0 => {}
                _ => return None,
            }
        }
        i += 1;
    }
    Some(out)
}

fn inflate(data: &[u8], most: u64) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data).take(most + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= most).then_some(out)
}

enum Order {
    Le,
    Be,
}

/// 讀到結尾符號為止；沒有結尾符號就讀完。回傳文字與後面剩下的內容，內容不合法時回傳 None。
/// `pad` 表示結尾少寫了一個位元組，當作補上零。
fn until_nul16(data: &[u8], order: Order, pad: bool) -> Option<(String, &[u8])> {
    let mut units = Vec::new();
    for (i, p) in data.chunks(2).enumerate() {
        let p = match *p {
            [a, b] => [a, b],
            [a] if pad => [a, 0],
            _ => return None,
        };
        let u = match order {
            Order::Le => u16::from_le_bytes(p),
            Order::Be => u16::from_be_bytes(p),
        };
        if u == 0 {
            return Some((String::from_utf16(&units).ok()?, data.get(i * 2 + 2..).unwrap_or_default()));
        }
        units.push(u);
    }
    Some((String::from_utf16(&units).ok()?, &[]))
}

fn utf16_with_bom(data: &[u8], pad: bool) -> Option<(String, &[u8])> {
    match data.get(..2)? {
        [0xff, 0xfe] => until_nul16(&data[2..], Order::Le, pad),
        [0xfe, 0xff] => until_nul16(&data[2..], Order::Be, pad),
        _ => None,
    }
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|x| *x as char).collect()
}

/// 只往前走、不重抄剩下的內容，否則滿是分隔符號的欄位會慢到停住。
fn text(enc: u8, data: &[u8]) -> Option<(String, &[u8])> {
    Some(match enc {
        0 | 3 => {
            let end = data.iter().position(|b| *b == 0);
            let body = &data[..end.unwrap_or(data.len())];
            let s = if enc == 0 { latin1(body) } else { std::str::from_utf8(body).ok()?.to_string() };
            (s, end.map_or(&[], |i| &data[i + 1..]))
        }
        // 有些軟體少寫一個結尾位元組，或沒寫 BOM，依序補上再試
        1 => utf16_with_bom(data, false).or_else(|| utf16_with_bom(data, true))
            .or_else(|| until_nul16(data, Order::Le, false)).or_else(|| until_nul16(data, Order::Le, true))?,
        2 => until_nul16(data, Order::Be, false).or_else(|| until_nul16(data, Order::Be, true))?,
        _ => return None,
    })
}

fn decode_body(major: u8, unsync: bool, flags: u16, mut data: Vec<u8>, most: u64) -> Option<Vec<u8>> {
    if major == 4 {
        let mut head = Vec::new();
        if flags & 0x0009 != 0 {
            let rest = data.split_off(data.len().min(4));
            head = std::mem::replace(&mut data, rest);
        }
        if flags & 0x0002 != 0 || unsync {
            data = unsynch(&data).unwrap_or(data);
        }
        if flags & 0x0004 != 0 {
            return None;
        }
        if flags & 0x0008 != 0 {
            data = inflate(&data, most).or_else(|| inflate(&[head, data].concat(), most))?;
        }
    } else if major == 3 {
        if flags & 0x0080 != 0 {
            data = data.get(4..)?.to_vec();
        }
        if flags & 0x0040 != 0 {
            return None;
        }
        if flags & 0x0080 != 0 {
            data = inflate(&data, most)?;
        }
    }
    Some(data)
}

fn frame(id: &'static str, major: u8, data: &[u8]) -> Option<Frame> {
    let mut f = Frame { id, desc: String::new(), text: Vec::new(), latin: false };
    if id == "UFID" {
        let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
        f.desc = (!data.is_empty()).then(|| latin1(&data[..end]))?;
        f.text.push(data.get(end + 1..).unwrap_or_default().iter().filter(|b| b.is_ascii()).map(|b| *b as char).collect());
        return Some(f);
    }
    let (enc, mut rest) = (*data.first()?, &data[1..]);
    f.latin = enc == 0 && id != "USLT";
    // 舊版不支援多個值，後面全是零就是填充
    let fill = if major < 4 { data.iter().rev().take_while(|b| **b == 0).count() } else { 0 };
    if enc > 3 {
        return None;
    }
    if id == "TXXX" || id == "USLT" {
        // 歌詞的說明前面還有三個字的語言
        rest = rest.get(if id == "USLT" { 3 } else { 0 }..)?;
        if rest.is_empty() {
            return None;
        }
        (f.desc, rest) = text(enc, rest)?;
    }
    if rest.is_empty() || (id == "TXXX" && rest.len() <= fill) {
        return None;
    }
    while !rest.is_empty() && f.text.len() < MAX_VALUES {
        let s;
        (s, rest) = text(enc, rest)?;
        f.text.push(match id {
            "TDOR" | "TDRC" => timestamp(&s),
            // 歌詞夠長，自己就看得出是哪一種編碼，和歌詞檔同一套
            "USLT" if enc == 0 => charset::lyrics(&s.chars().map(|c| c as u8).collect::<Vec<_>>())?,
            _ => s,
        });
        if rest.len() <= fill {
            break;
        }
    }
    Some(f)
}

/// 日期只留下看得懂的部分，寫法同 mutagen 的 ID3TimeStamp。
fn timestamp(s: &str) -> String {
    let mut parts: Vec<String> = vec![String::new()];
    let mut in_space = false;
    for c in s.chars() {
        let space = is_space(c);
        if matches!(c, '-' | 'T' | ':' | '/' | '.') || (space && !in_space) {
            parts.push(String::new());
        } else if !space {
            parts.last_mut().expect("至少一段").push(c);
        }
        in_space = space;
    }
    let mut out = String::new();
    for (i, p) in parts.iter().take(6).enumerate() {
        let p = p.strip_prefix('+').unwrap_or(p);
        let Some(n) = p.chars().map(digit).collect::<Option<Vec<_>>>().filter(|d| !d.is_empty()) else { break };
        let n: String = n.iter().map(|d| char::from(b'0' + *d as u8)).collect();
        let n = n.trim_start_matches('0');
        if i > 0 {
            out.push(['-', '-', ' ', ':', ':'][i - 1]);
        }
        out.push_str(&if i == 0 { format!("{n:0>4}") } else { format!("{n:0>2}") });
    }
    out
}

fn known(name: &[u8]) -> bool {
    name.len() == 4 && std::str::from_utf8(name).is_ok_and(|n| !n.contains(' ') && KNOWN.split(' ').any(|k| k == n))
}

/// 沿著欄位走一遍，回傳認得幾個欄位，以及最後超出多少。
fn walk(body: &mut Body, synchsafe: bool) -> R<(usize, i64)> {
    let (len, mut o, mut hits) = (body.len(), 0u64, 0);
    while o + 10 < len {
        let part = body.get(o, 10)?;
        if part.iter().all(|b| *b == 0) {
            return Ok((hits, -(((len - o) % 10) as i64)));
        }
        o += 10 + size(&part[4..8], synchsafe);
        hits += known(&part[..4]) as usize;
    }
    Ok((hits, o as i64 - len as i64))
}

fn size(b: &[u8], synchsafe: bool) -> u64 {
    if synchsafe { padded(b) as u64 } else { b.iter().fold(0, |n, x| n << 8 | *x as u64) }
}

/// 2.4 的標籤是不是把長度寫成一般整數。
fn plain_sizes(body: &mut Body) -> R<bool> {
    let (a, ao) = walk(body, true)?;
    let (b, bo) = walk(body, false)?;
    Ok(b > a || (a == b && ao >= 1 && bo <= 1))
}

/// 讀 `at` 位置的標籤。沒有標籤時回傳 None。
pub fn read(src: &mut Src, at: u64) -> R<Option<Id3>> {
    let head = src.at(at, 10)?;
    if head.len() < 10 || &head[..3] != b"ID3" || !(2..=4).contains(&head[3]) {
        let v1 = version1(src, true)?.map(|f| recode(f, src));
        return match v1 {
            Some(frames) => Ok(Some(finish(Vec::new(), frames, 0))),
            None if head.len() < 10 || &head[..3] != b"ID3" => Ok(None),
            None => fail("不支援的 ID3 版本"),
        };
    }
    let (major, flags) = (head[3], head[5]);
    if head[6..].iter().any(|b| b & 0x80 != 0) || flags & [0, 0, 0, 0x1f, 0x0f][major as usize] != 0 {
        return fail("ID3 標頭不正確");
    }
    let total = padded(&head[6..]) as u64;
    let (mut start, mut left) = (at + 10, total);
    if flags & 0x40 != 0 {
        let ext = src.exact(start, 4)?;
        // 有些軟體設了旗標卻沒寫延伸標頭，後面直接就是欄位
        if !known(&ext) {
            let n = if major == 4 {
                if ext.iter().any(|b| b & 0x80 != 0) {
                    return fail("ID3 延伸標頭不正確");
                }
                (padded(&ext) as u64).checked_sub(4).ok_or("ID3 延伸標頭不正確")?
            } else {
                size(&ext, false)
            };
            left = left.checked_sub(4 + n).ok_or("ID3 延伸標頭不正確")?;
            start += 4 + n;
        }
    }
    if left > src.len.saturating_sub(start) {
        return fail("ID3 不完整");
    }
    let (unsync, sung) = (flags & 0x80 != 0, src.lyrics);
    let mut body = if major < 4 && unsync {
        let raw = src.exact(start, left)?;
        Body::Mem(unsynch(&raw).unwrap_or(raw))
    } else {
        Body::File(src, start, left)
    };

    let synchsafe = major == 4 && !plain_sizes(&mut body)?;
    let (hl, nl) = if major == 2 { (6u64, 3usize) } else { (10, 4) };
    let (mut o, len, mut frames) = (0u64, body.len(), Vec::new());
    let mut words = MAX_TEXT;
    while o + hl <= len && frames.len() < MAX_FRAMES {
        let h = body.get(o, hl)?;
        if h[..nl].iter().all(|b| *b == 0) {
            break;
        }
        let n = size(&h[nl..if major == 2 { 6 } else { 8 }], synchsafe);
        let at = o + hl;
        o = at + n;
        let name = h[..nl].strip_suffix(b"\0").unwrap_or(&h[..nl]);
        let name = V22.iter().find(|(k, _)| k.as_bytes() == name).map_or(name, |(_, v)| v.as_bytes());
        let Some(id) = WANTED.iter().find(|w| w.as_bytes() == name).filter(|w| n > 0 && (sung || **w != "USLT")) else { continue };
        let flags = if major == 2 { 0 } else { u16::from_be_bytes([h[8], h[9]]) };
        if n > words {
            continue;
        }
        let data = body.get(at, n)?;
        let Some(data) = decode_body(major, unsync, flags, data, words) else { continue };
        words = words.saturating_sub(data.len() as u64);
        frames.extend(frame(id, major, &data));
    }
    let v1 = version1(src, major == 4)?.unwrap_or_default();
    Ok(Some(finish(recode(frames, src), recode(v1, src), total + 10)))
}

/// 寬鬆地打開的標籤：標頭或長度寫壞時，剩下的照樣看。
struct Loose<'a> {
    major: u8,
    unsync: bool,
    synchsafe: bool,
    body: Body<'a>,
    end: u64,
    /// 標籤說自己比檔案還長
    cut: bool,
}

fn open(src: &mut Src, at: u64) -> R<Option<Loose<'_>>> {
    let head = src.at(at, 10)?;
    if head.len() < 10 || !head.starts_with(b"ID3") || !(2..=4).contains(&head[3]) {
        return Ok(None);
    }
    let (major, flags) = (head[3], head[5]);
    let total = size(&head[6..], head[6..].iter().all(|b| b & 0x80 == 0));
    let (mut start, end) = (at + 10, (at + 10).saturating_add(total));
    let cut = end > src.len;
    let end = end.min(src.len);
    if flags & 0x40 != 0 && major > 2 {
        let ext = src.at(start, 4)?;
        if ext.len() == 4 && !known(&ext) {
            let n = if major == 4 { padded(&ext) as u64 } else { 4 + size(&ext, false) };
            start += if start + n < end { n } else { 0 };
        }
    }
    let unsync = flags & 0x80 != 0;
    let mut body = if major < 4 && unsync {
        let raw = src.at(start, end - start)?;
        Body::Mem(unsynch(&raw).unwrap_or(raw))
    } else {
        Body::File(src, start, end - start)
    };
    let synchsafe = major == 4 && !plain_sizes(&mut body)?;
    Ok(Some(Loose { major, unsync, synchsafe, body, end, cut }))
}

/// 讀 `at` 位置的標籤裡的文字，規則和 `pictures` 一樣寬鬆；內容不確定的欄位不要。
/// 回傳標籤結束的位置；沒有標籤時是 None。
pub fn texts(src: &mut Src, at: u64) -> R<Option<(Raw, u64)>> {
    let Some(Loose { major, unsync, synchsafe, mut body, end, .. }) = open(src, at)? else { return Ok(None) };
    let (hl, nl) = if major == 2 { (6u64, 3usize) } else { (10, 4) };
    let (mut o, len, mut frames, mut words) = (0u64, body.len(), Vec::new(), MAX_TEXT);
    for _ in 0..MAX_FRAMES {
        let h = body.get(o, hl)?;
        // 名稱不像欄位、或比標籤還長的，後面已經不是標籤了
        let field = |h: &[u8], left: u64| {
            let name = h.get(..nl)?;
            let name = name.strip_suffix(b"\0").unwrap_or(name);
            let n = size(h.get(nl..if major == 2 { 6 } else { 8 })?, synchsafe);
            (name.len() > 2 && name.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) && hl + n <= left).then_some(n)
        };
        let Some(n) = field(&h, len - o) else { break };
        let at = o + hl;
        o = at + n;
        // 接下來不是另一個欄位、填充或聲音：長度或內容錯開了，這一欄也不可信
        let next = body.get(o, hl)?;
        if !matches!(next.first(), None | Some(0 | 0xff)) && field(&next, len - o).is_none() {
            break;
        }
        let name = h[..nl].strip_suffix(b"\0").unwrap_or(&h[..nl]);
        let name = V22.iter().find(|(k, _)| k.as_bytes() == name).map_or(name, |(_, v)| v.as_bytes());
        let Some(id) = WANTED.iter().find(|w| w.as_bytes() == name).filter(|_| n > 0 && n <= words) else { continue };
        let flags = if major == 2 { 0 } else { u16::from_be_bytes([h[8], h[9]]) };
        let data = body.get(at, n)?;
        let Some(data) = decode_body(major, unsync, flags, data, words) else { continue };
        words = words.saturating_sub(data.len() as u64);
        if sure(id, &data) {
            frames.extend(frame(id, major, &data));
        }
    }
    Ok(Some((finish(frames, Vec::new(), 0).raw(), end)))
}

/// 看得出是哪一種編碼：寫著 Latin-1 卻有別的位元組的，多半是 Shift_JIS 或 Big5；沒有 BOM 的 UTF-16 分不出順序。
fn sure(id: &str, data: &[u8]) -> bool {
    match data.first() {
        _ if id == "UFID" || id == "USLT" => true,
        Some(0) => data.is_ascii(),
        Some(1) => data[1..].starts_with(&[0xff, 0xfe]) || data[1..].starts_with(&[0xfe, 0xff]),
        _ => true,
    }
}

/// 檔尾的 ID3v1，只要全部是 ASCII 的欄位。
pub fn old_texts(src: &mut Src) -> R<Raw> {
    let mut v = version1(src, false)?.unwrap_or_default();
    v.retain(|f| f.text.iter().all(|t| t.is_ascii()));
    Ok(finish(Vec::new(), v, 0).raw())
}

/// 不在該在的地方的標籤：檔案開頭有幾個多餘的位元組，或接在最後面。
/// 結尾的那個要剛好到檔尾才算，不然接在一起的好幾首歌，會把最後一首的名稱當成整個檔案的。
pub fn astray(src: &mut Src) -> R<Vec<u64>> {
    let mut out = Vec::new();
    let last = src.len.saturating_sub(1 << 20);
    for (from, n, tail) in [(0, 4096, false), (last, 1 << 20, true)] {
        let area = src.at(from, n)?;
        for (i, h) in area.windows(14).enumerate().filter(|x| x.1.starts_with(b"ID3")) {
            let named = h[10..13].iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
            let end = from + i as u64 + 10 + padded(&h[6..10]) as u64;
            if (2..=4).contains(&h[3]) && h[4] == 0 && h[6..10].iter().all(|b| b & 0x80 == 0) && named && (!tail || end + 256 >= src.len) {
                out.push(from + i as u64);
            }
        }
    }
    // 最前面的那個已經看過
    out.retain(|at| *at > 0);
    out.truncate(8);
    Ok(out)
}

/// 讀 `at` 位置的標籤裡的圖，回傳標籤結束的位置；沒有標籤時是 None。
/// 比 `read` 寬鬆：標頭、長度或說明文字寫壞時，剩下的照樣找。
pub fn pictures(src: &mut Src, at: u64, out: &mut Pics) -> R<Option<u64>> {
    let Some(Loose { major, unsync, synchsafe, mut body, end, cut }) = open(src, at)? else { return Ok(None) };
    out.torn |= cut;
    let (hl, nl) = if major == 2 { (6u64, 3usize) } else { (10, 4) };
    let (mut o, len, mut inflated) = (0u64, body.len(), pics::MAX_IMAGE);
    for _ in 0..MAX_FRAMES {
        let h = body.get(o, hl)?;
        if h.len() < hl as usize || h[..nl].iter().all(|b| *b == 0) {
            break;
        }
        let n = size(&h[nl..if major == 2 { 6 } else { 8 }], synchsafe);
        let at = o + hl;
        o = at + n;
        // 從 2.2 升上來的標籤，名稱可能還是舊的三個字
        let old = h.starts_with(b"PIC") && (major == 2 || h[3] == 0);
        if n == 0 || !(old || h.starts_with(b"APIC")) {
            continue;
        }
        out.torn |= o > len;
        if !out.fits(n) {
            continue;
        }
        let flags = if major == 2 { 0 } else { u16::from_be_bytes([h[8], h[9]]) };
        let data = body.get(at, n)?;
        let Some(data) = decode_body(major, unsync, flags, data, inflated) else {
            out.torn = true;
            continue;
        };
        // 沒壓縮的圖片不會比檔案大，不必算
        inflated -= if data.len() as u64 > n { data.len() as u64 } else { 0 };
        // 說明文字寫壞時會切錯地方，直接找圖片的開頭
        let (found, rough) = (image(old, &data), pics::trim(&data));
        let good = |d| pics::kind(pics::trim(d)).is_some();
        match found {
            Some((kind, d)) if good(d) || !good(rough) => out.add(kind as u32, d.to_vec()),
            _ if good(rough) => out.add(0, rough.to_vec()),
            _ => out.torn |= data.iter().skip(32).any(|b| *b != 0),
        }
    }
    Ok(Some(end))
}

/// 圖片欄位：編碼、格式、種類、說明、內容。
fn image(old: bool, data: &[u8]) -> Option<(u8, &[u8])> {
    let (enc, rest) = (*data.first()?, &data[1..]);
    let rest = if old { rest.get(3..)? } else { &rest[rest.iter().position(|b| *b == 0)? + 1..] };
    let kind = *rest.first()?;
    let (_, d) = text(enc, rest.get(1..).filter(|x| !x.is_empty())?)?;
    // 全是零的是填充
    d.iter().any(|b| *b != 0).then_some((kind, d))
}

/// 標成 Latin-1 的欄位，多半是舊軟體直接存進去的 Shift_JIS、Big5、GBK。一個標籤的一起看是哪一種。
fn recode(mut list: Vec<Frame>, src: &Src) -> Vec<Frame> {
    let bytes = |s: &str| s.chars().map(|c| c as u8).collect::<Vec<u8>>();
    let mut odd: Vec<&mut String> = list.iter_mut().filter(|f| f.latin && !src.old).flat_map(|f| &mut f.text).filter(|s| !s.is_ascii()).collect();
    if !odd.is_empty() {
        let all: Vec<Vec<u8>> = odd.iter().map(|s| bytes(s)).collect();
        let e = charset::fields(&all, src.latin);
        odd.iter_mut().zip(&all).for_each(|(s, b)| **s = charset::text(e, b));
    }
    list
}

fn version1(src: &mut Src, v24: bool) -> R<Option<Vec<Frame>>> {
    let data = src.at(src.len.saturating_sub(131), 131)?;
    let find = |pat: &[u8]| data.windows(pat.len()).position(|w| w == pat);
    let Some(i) = find(b"TAG") else { return Ok(None) };
    if find(b"APETAGEX").is_some_and(|a| i == a + 3) {
        return Ok(None);
    }
    let d = &data[i..];
    if !(124..=128).contains(&d.len()) {
        return Ok(None);
    }
    let field = |a: usize, n: usize| {
        let b = d[a..a + n].split(|b| *b == 0).next().unwrap_or_default();
        latin1(b.trim_ascii())
    };
    let year = d.len() - 124;
    let comment = &d[93 + year..123 + year];
    let mut out = Vec::new();
    let mut add = |id, s: String| {
        if !s.is_empty() {
            out.push(Frame { id, desc: String::new(), text: vec![s], latin: true });
        }
    };
    add("TIT2", field(3, 30));
    add("TPE1", field(33, 30));
    add("TALB", field(63, 30));
    let y = field(93, year);
    add(if v24 { "TDRC" } else { "TYER" }, if v24 { timestamp(&y) } else { y });
    if comment[28] == 0 && comment[29] != 0 {
        add("TRCK", comment[29].to_string());
    }
    if d[d.len() - 1] != 255 {
        add("TCON", d[d.len() - 1].to_string());
    }
    Ok(Some(out))
}

/// 合併重複欄位、補上 ID3v1，並把舊版欄位換成 2.4 的寫法。
fn finish(found: Vec<Frame>, v1: Vec<Frame>, size: u64) -> Id3 {
    let mut frames: Vec<Frame> = Vec::new();
    for f in found {
        match frames.iter_mut().find(|x| x.id == f.id && x.desc == f.desc) {
            Some(old) if f.id == "UFID" => old.text = f.text,
            Some(old) => {
                for t in f.text {
                    if old.text.len() < MAX_VALUES && !old.text.contains(&t) {
                        old.text.push(t);
                    }
                }
            }
            None => frames.push(f),
        }
    }
    let mut tail = Vec::new();
    for f in v1 {
        if !frames.iter().any(|x| x.id == f.id) {
            tail.push(f.id);
            frames.push(f);
        }
    }
    if let Some(f) = frames.iter_mut().find(|f| f.id == "TCON") {
        f.text = f.text.iter().flat_map(|t| genres(t)).collect();
    }
    let mut pop = |id: &str| match frames.iter().position(|f| f.id == id) {
        Some(i) => frames.remove(i).text,
        None => Vec::new(),
    };
    let (tyer, _, _, tory) = (pop("TYER"), pop("TDAT"), pop("TIME"), pop("TORY"));
    let mut dates = |id: &'static str, text: Vec<String>| {
        if !text.is_empty() && !frames.iter().any(|f| f.id == id) {
            frames.push(Frame { id, desc: String::new(), text, latin: false });
        }
    };
    // 之後只用到年份，月日不必還原
    dates("TDRC", tyer.iter().filter_map(|y| year_only(y)).collect());
    dates("TDOR", if tory.is_empty() { tory } else { tory.join("\0").split(',').map(timestamp).collect() });
    Id3 { frames, size, tail }
}

fn year_only(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|x| x.iter().all(u8::is_ascii_digit));
    let ok = digits(0..4) && (b.len() == 4 || (b.len() == 10 && b[4] == b'-' && digits(5..7) && b[7] == b'-' && digits(8..10)));
    ok.then(|| s[..4].to_string())
}

/// 把「17」「(17)Rock」這類代號換成曲風名稱。
fn genres(value: &str) -> Vec<String> {
    let name = |s: &str| match s {
        "CR" => "Cover".to_string(),
        "RX" => "Remix".to_string(),
        n => n.parse::<usize>().ok().and_then(|i| GENRES.get(i)).unwrap_or(&"Unknown").to_string(),
    };
    let numeric = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if (numeric(value) && value.parse::<u64>().is_ok_and(|n| n < 256)) || value == "CR" || value == "RX" {
        return vec![name(value)];
    }
    let (mut out, mut rest) = (Vec::new(), value);
    while let Some((id, tail)) = rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
        if !(numeric(id) || id == "CR" || id == "RX") {
            break;
        }
        out.push(name(id));
        rest = tail;
    }
    let rest = rest.split('\n').next().unwrap_or_default();
    let rest = if rest.starts_with("((") { &rest[1..] } else { rest };
    if !rest.is_empty() && !out.iter().any(|x| x == rest) {
        out.push(rest.to_string());
    }
    out
}

impl Id3 {
    pub fn has(&self, id: &str) -> bool {
        self.frames.iter().any(|f| f.id == id)
    }

    fn all(&self, id: &str) -> Vec<String> {
        self.frames.iter().filter(|f| f.id == id).flat_map(|f| f.text.iter().cloned()).collect()
    }

    fn user(&self, name: &str) -> Vec<String> {
        self.frames.iter().filter(|f| f.id == "TXXX" && f.desc.to_lowercase() == name).flat_map(|f| f.text.iter().cloned()).collect()
    }

    pub fn raw(&self) -> Raw {
        let mut r = Raw::new();
        for (k, id) in [("title", "TIT2"), ("artist", "TPE1"), ("album", "TALB"), ("albumartist", "TPE2"), ("composer", "TCOM"),
                        ("lyricist", "TEXT"), ("track", "TRCK"), ("disc", "TPOS"), ("genre", "TCON"), ("label", "TPUB"),
                        ("isrc", "TSRC"), ("copyright", "TCOP")] {
            r.insert(k, self.all(id));
        }
        for (k, name) in [("catalog", "catalognumber"), ("arranger", "arranger"), ("mb_album", "musicbrainz album id"),
                          ("mb_artist", "musicbrainz artist id"), ("rg_track", "replaygain_track_gain"),
                          ("rg_track_peak", "replaygain_track_peak"), ("rg_album", "replaygain_album_gain"), ("rg_album_peak", "replaygain_album_peak")] {
            r.insert(k, self.user(name));
        }
        for (k, id, name) in [("title_sort", "TSOT", "titlesort"), ("artist_sort", "TSOP", "artistsort"), ("album_sort", "TSOA", "albumsort"),
                              ("albumartist_sort", "TSO2", "albumartistsort"), ("composer_sort", "TSOC", "composersort")] {
            let v = self.all(id);
            r.insert(k, if v.is_empty() { self.user(name) } else { v });
        }
        // 先後和 `vorbis::MAP` 相同，USLT 就是 UNSYNCEDLYRICS；每一種語言各是完整的一份，只要第一份有字的
        let sung = self.all("USLT").into_iter().find(|t| !strip(t).is_empty());
        r.insert("lyrics", [self.user("lyrics"), sung.into_iter().collect(), self.user("unsyncedlyrics"), self.user("unsynced lyrics"), self.user("uslt")]
            .into_iter().find(|v| !clean(v).is_empty()).unwrap_or_default());
        r.insert("date", [self.all("TDOR"), self.all("TDRC")].concat());
        r.insert("mb_track", self.frames.iter().filter(|f| f.id == "UFID" && f.desc.contains("musicbrainz"))
            .flat_map(|f| f.text.iter().cloned()).collect());
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn genre_codes() {
        assert_eq!(genres("17"), ["Rock"]);
        assert_eq!(genres("(17)"), ["Rock"]);
        assert_eq!(genres("(17)Rock"), ["Rock"]);
        assert_eq!(genres("(17)(RX)Anime"), ["Rock", "Remix", "Anime"]);
        assert_eq!(genres("アニメ"), ["アニメ"]);
        assert_eq!(genres("((Foo)"), ["(Foo)"]);
    }

    #[test]
    fn dates() {
        assert_eq!(timestamp("2019-05-03T10"), "2019-05-03 10");
        assert_eq!(timestamp("2019年"), "");
        assert_eq!(timestamp("2019.5"), "2019-05");
        assert_eq!(year_only("2019"), Some("2019".into()));
        assert_eq!(year_only("2019/5"), None);
    }

    #[test]
    fn text_encodings() {
        let utf16: Vec<u8> = "曲\0名".encode_utf16().flat_map(u16::to_le_bytes).collect();
        // 少了 BOM 也讀得出來，2.4 的多個值要分開
        assert_eq!(text(1, &utf16).unwrap().0, "曲");
        assert_eq!(frame("TPE1", 4, &[&[3][..], "甲\0乙".as_bytes()].concat()).unwrap().text, ["甲", "乙"]);
        assert_eq!(unsynch(&[0xff, 0, 0xe0]), Some(vec![0xff, 0xe0]));
        assert_eq!(unsynch(&[0xff, 0xfe]), None);
    }

    /// 在另一個執行緒跑；超過時間就算失敗，不會卡住整個測試。
    fn within(secs: u64, f: impl FnOnce() + Send + 'static) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || (f(), tx.send(())));
        rx.recv_timeout(std::time::Duration::from_secs(secs)).expect("太久或失敗");
    }

    fn packed(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        std::io::Write::write_all(&mut z, body).unwrap();
        let z = z.finish().unwrap();
        let synch = |n: usize| [21, 14, 7, 0].map(|s| (n >> s & 127) as u8);
        [&id[..], &synch(z.len() + 4), &[0, 9], &[0; 4], &z].concat()
    }

    fn saved(frames: &[Vec<u8>], then: impl FnOnce(&mut Src)) {
        let body = frames.concat();
        let size = [21, 14, 7, 0].map(|s| (body.len() >> s & 127) as u8);
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.mp3");
        std::fs::write(&p, [&b"ID3\x04\0\0"[..], &size, &body, &[0; 200]].concat()).unwrap();
        then(&mut Src::open(&p).unwrap());
    }

    fn whole(frames: &[Vec<u8>]) -> Id3 {
        let mut out = None;
        saved(frames, |s| out = read(s, 0).unwrap());
        out.unwrap()
    }

    /// 有聲音的 MP3，讀到的歌詞；同時確認歌詞不影響掃描時讀到的內容。
    fn lyrics(major: u8, frames: &[Vec<u8>]) -> Option<String> {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("檔名.mp3");
        let save = |frames: &[Vec<u8>]| {
            let body = frames.concat();
            let size = [21, 14, 7, 0].map(|s| (body.len() >> s & 127) as u8);
            let sound = [&[0xffu8, 0xfb, 0x90, 0][..], &[0; 413]].concat().repeat(8);
            std::fs::write(&p, [&[b'I', b'D', b'3', major, 0, 0][..], &size, &body, &sound].concat()).unwrap();
        };
        let title = made(major, "TIT2", &[&[3][..], "歌名".as_bytes()].concat());
        save(std::slice::from_ref(&title));
        let bare = crate::tags::read(&p);
        assert_eq!((bare["ok"].as_bool(), bare["title"].as_str()), (Some(true), Some("歌名")));
        // 歌詞通常寫在歌名後面，也可能在前面
        save(&[frames, &[title]].concat());
        assert_eq!(crate::tags::read(&p), bare);
        crate::tags::lyrics(&p)
    }

    fn made(major: u8, id: &str, body: &[u8]) -> Vec<u8> {
        let n = body.len();
        match major {
            2 => [match id { "USLT" => "ULT", "TXXX" => "TXX", _ => "TT2" }.as_bytes(), &(n as u32).to_be_bytes()[1..], body].concat(),
            3 => [id.as_bytes(), &(n as u32).to_be_bytes(), &[0; 2], body].concat(),
            _ => [id.as_bytes(), &[21, 14, 7, 0].map(|s| (n >> s & 127) as u8), &[0; 2], body].concat(),
        }
    }

    /// 歌詞欄位：編碼、三個字的語言、說明、歌詞。
    fn uslt(major: u8, enc: u8, lang: &str, desc: &str, text: &[u8]) -> Vec<u8> {
        let wide = |s: &str| match enc {
            1 => [&[0xff, 0xfe][..], &s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>(), &[0, 0]].concat(),
            2 => [&s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>()[..], &[0, 0]].concat(),
            _ => [s.as_bytes(), &[0]].concat(),
        };
        made(major, "USLT", &[&[enc], lang.as_bytes(), &wide(desc), text].concat())
    }

    const SONG: &str = "[ti:歌]\r\n[00:01.00]夜の歌 “é”\r\n[00:12.34]次の行";

    /// MP3 的歌詞：每一版、每一種編碼、有沒有語言與說明都一樣。
    #[test]
    fn lyrics_in_every_encoding() {
        let le = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        let be = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<_>>();
        for major in [2, 3, 4] {
            for (enc, text) in [(1, [&[0xff, 0xfe][..], &le(SONG)].concat()), (1, [&[0xfe, 0xff][..], &be(SONG)].concat()), (1, [&[0xff, 0xfe][..], &le(SONG), &[0, 0]].concat()), (1, le(SONG)),
                                (2, be(SONG)), (3, SONG.into()), (3, [SONG.as_bytes(), &[0]].concat())] {
                for (lang, desc) in [("jpn", ""), ("XXX", "說明"), ("\0\0\0", "")] {
                    assert_eq!(lyrics(major, &[uslt(major, enc, lang, desc, &text)]).as_deref(), Some(SONG), "2.{major} 編碼 {enc} {lang:?}");
                }
            }
            // 說明是空的時候，有些軟體連 BOM 都不寫
            let bare = made(major, "USLT", &[&b"\x01eng\0\0\xff\xfe"[..], &le(SONG)].concat());
            assert_eq!(lyrics(major, &[bare]).as_deref(), Some(SONG));
        }
        // 標成 Latin-1 的，和歌詞檔一樣看內容認；真的是西歐文字的也對
        let old = "[00:01.00]半島鐵盒\n[00:05.00]火車叨位去\n[00:09.00]爺爺泡的茶";
        for (e, t) in [(encoding_rs::BIG5, old), (encoding_rs::SHIFT_JIS, "[00:01.00]夜の歌\n[00:05.00]約束の場所"), (encoding_rs::WINDOWS_1252, "Non, je ne regrette rien\nÇa m’est bien égal"), (encoding_rs::UTF_8, old), (encoding_rs::UTF_8, "Plain words")] {
            assert_eq!(lyrics(3, &[uslt(3, 0, "eng", "", &e.encode(t).0)]).as_deref(), Some(t), "{}", e.name());
        }
        // 哪一種都不像的，寧可沒有
        assert_eq!(lyrics(3, &[uslt(3, 0, "rus", "", &encoding_rs::WINDOWS_1251.encode("Первая строка песни\nВторая строка песни").0)]), None);
    }

    /// 同時有好幾份時，先後和 FLAC 的欄位相同：LYRICS、UNSYNCEDLYRICS（在 ID3 就是 USLT）。
    #[test]
    fn lyrics_in_order() {
        let own = |name: &str, text: &str| made(4, "TXXX", &[&[3], name.as_bytes(), &[0], text.as_bytes()].concat());
        let sung = |lang: &str, text: &str| uslt(4, 3, lang, "", text.as_bytes());
        for (frames, want) in [
            (vec![own("LYRICS", "甲")], Some("甲")),
            (vec![own("lyrics", "甲")], Some("甲")),
            (vec![own("UNSYNCEDLYRICS", "丙")], Some("丙")),
            (vec![own("UNSYNCED LYRICS", "丁")], Some("丁")),
            // ffmpeg 轉出來的
            (vec![own("USLT", "戊")], Some("戊")),
            (vec![own("UNSYNCEDLYRICS", "丙"), sung("jpn", "乙"), own("LYRICS", "甲")], Some("甲")),
            (vec![own("UNSYNCEDLYRICS", "丙"), sung("jpn", "乙"), own("LYRICS", " \n")], Some("乙")),
            // 兩種語言各是完整的一份，接在一起會變成兩倍長
            (vec![sung("eng", ""), sung("jpn", "原文"), sung("chi", "譯文")], Some("原文")),
            (vec![sung("jpn", "乙"), sung("XXX", "乙")], Some("乙")),
            (vec![own("LYRICSBY", "別的")], None),
            (vec![], None),
        ] {
            assert_eq!(lyrics(4, &frames).as_deref(), want, "{want:?}");
        }
        // 上限和歌詞檔相同；很長的歌詞不會讓後面的歌名讀不到
        assert_eq!(lyrics(4, &[sung("eng", &"x".repeat(5 << 20))]), None);
        assert_eq!(lyrics(4, &[sung("eng", &"x".repeat(3 << 20)), sung("jpn", &"y".repeat(3 << 20))]), None);
    }

    /// 全是分隔符號的欄位：原本每個值都重抄一次後面全部的內容，幾十 KB 的檔案就能讓掃描停住。
    #[test]
    fn endless_values() {
        within(20, || {
            for (enc, major) in [(0, 4), (1, 4), (2, 4), (3, 4), (3, 3), (1, 3)] {
                let mut data = vec![0; 1 << 20];
                (data[0], *data.last_mut().unwrap()) = (enc, 1);
                assert!(frame("TPE1", major, &data).is_none_or(|f| f.text.len() <= MAX_VALUES));
            }
            let t = whole(&[packed(b"TPE1", &[&[3][..], &vec![0; 60 << 20]].concat()), packed(b"TIT2", b"\x03ok")]);
            assert_eq!(t.all("TIT2"), ["ok"]);
        });
    }

    /// 解壓縮的上限是整個標籤合計，不是每個欄位各算各的。
    #[test]
    fn inflated_text_is_limited_as_a_whole() {
        let big = |i: u8| packed(b"TXXX", &[&[0, b'a' + i, 0][..], &vec![b'x'; 3 << 20]].concat());
        let t = whole(&[big(0), big(1), big(2), packed(b"TIT2", b"\x03ok")]);
        assert_eq!(t.all("TIT2"), ["ok"]);
        assert!(t.frames.iter().flat_map(|f| &f.text).map(String::len).sum::<usize>() <= 4 << 20);
        let image = packed(b"APIC", &[&b"\0image/png\0\x03\0"[..], &vec![b'x'; 40 << 20]].concat());
        let mut out = Pics::default();
        saved(&[image.clone(), image], |s| assert!(pictures(s, 0, &mut out).unwrap().is_some()));
        assert_eq!(out.sorted().len(), 1);
    }
}
