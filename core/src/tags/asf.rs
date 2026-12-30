//! WMA：外殼是 ASF，一個個「物件」接在一起，每個前面有 16 個位元組的代號與 8 個位元組的長度。
//! 副檔名是 `.wma`、其實是影片的也讀得到，用 mpv 會選的那一條聲音。
use super::pics::{self, Pics};
use super::reader::*;
use super::mkv::{FOREIGN, SILENT};
use super::{vorbis, Codec, Parsed, Raw, Sound};
use crate::charset;
use encoding_rs::WINDOWS_1252;
use std::collections::HashMap;

type Guid = [u8; 16];
const HEADER: Guid = [0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c];
const DATA: Guid = [0x36, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c];
const FILE: Guid = [0xa1, 0xdc, 0xab, 0x8c, 0x47, 0xa9, 0xcf, 0x11, 0x8e, 0xe4, 0, 0xc0, 0x0c, 0x20, 0x53, 0x65];
const STREAM: Guid = [0x91, 7, 0xdc, 0xb7, 0xb7, 0xa9, 0xcf, 0x11, 0x8e, 0xe6, 0, 0xc0, 0x0c, 0x20, 0x53, 0x65];
/// 後來才有的物件都放在這個物件裡面
const EXTENSION: Guid = [0xb5, 3, 0xbf, 0x5f, 0x2e, 0xa9, 0xcf, 0x11, 0x8e, 0xe3, 0, 0xc0, 0x0c, 0x20, 0x53, 0x65];
const EXT_STREAM: Guid = [0xcb, 0xa5, 0xe6, 0x14, 0x72, 0xc6, 0x32, 0x43, 0x83, 0x99, 0xa9, 0x69, 0x52, 6, 0x5b, 0x5a];
const CONTENT: Guid = [0x33, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c];
const EXT_CONTENT: Guid = [0x40, 0xa4, 0xd0, 0xd2, 7, 0xe3, 0xd2, 0x11, 0x97, 0xf0, 0, 0xa0, 0xc9, 0x5e, 0xa8, 0x50];
const METADATA: Guid = [0xea, 0xcb, 0xf8, 0xc5, 0xaf, 0x5b, 0x77, 0x48, 0x84, 0x67, 0xaa, 0x8c, 0x44, 0xfa, 0x4c, 0xca];
/// 超過 64 KB 的值、同名的第二個值以後都在這裡
const LIBRARY: Guid = [0x94, 0x1c, 0x23, 0x44, 0x98, 0x94, 0xd1, 0x49, 0xa1, 0x41, 0x1d, 0x13, 0x4e, 0x45, 0x70, 0x54];
const AUDIO: Guid = [0x40, 0x9e, 0x69, 0xf8, 0x4d, 0x5b, 0xcf, 0x11, 0xa8, 0xfd, 0, 0x80, 0x5f, 0x5c, 0x44, 0x2b];

/// 放授權與密鑰的三種物件（第一版、第二版、PlayReady）
const SEALS: [Guid; 3] = [
    [0xfb, 0xb3, 0x11, 0x22, 0x23, 0xbd, 0xd2, 0x11, 0xb4, 0xb7, 0, 0xa0, 0xc9, 0x55, 0xfc, 0x6e],
    [0x14, 0xe6, 0x8a, 0x29, 0x22, 0x26, 0x17, 0x4c, 0xb9, 0x35, 0xda, 0xe0, 0x7e, 0xe9, 0x28, 0x9c],
    [0x33, 0x85, 0x05, 0x43, 0x81, 0x69, 0xe6, 0x49, 0x9b, 0x74, 0xad, 0x12, 0xcb, 0x86, 0xd5, 0x8c],
];

/// 物件加上標籤最多看幾個，避免做壞的檔案拖住掃描；正常的檔案不到兩百個。
const MAX_STEPS: usize = 4000;
/// 其中不在剛讀進來的那一塊裡、要另外讀一次的最多幾個；網路資料夾上每一次都要等。
const MAX_JUMPS: usize = 64;
/// 標籤的文字合計最多讀多少。
const MAX_TEXT: u64 = 4 << 20;

pub(super) const LOCKED: &str = "有版權保護，不能播放";
pub(super) const CUT: &str = "檔案不完整";
/// 圖太多，或檔頭的寫法很怪
pub(super) const ODD: &str = "不支援這種檔案";
/// 正常的檔案只有幾條；FFmpeg 放得下 127 條
const MAX_STREAMS: usize = 100;

/// 正式的名稱換成 `vorbis::MAP` 認得的。依 MusicBrainz Picard 與 Mp3tag 的對照表。
const NAMES: [(&str, &str); 27] = [
    ("title", "title"), ("author", "artist"), ("copyright", "copyright"), ("wm/albumtitle", "album"), ("wm/albumartist", "albumartist"),
    ("wm/composer", "composer"), ("wm/writer", "lyricist"), ("wm/arrangedby", "arranger"), ("wm/arranger", "arranger"),
    ("wm/tracknumber", "tracknumber"), ("wm/track", "track"), ("wm/partofset", "discnumber"), ("wm/genre", "genre"), ("wm/publisher", "organization"),
    ("wm/isrc", "isrc"), ("wm/catalogno", "catalognumber"), ("wm/originalreleaseyear", "originalyear"), ("wm/year", "date"), ("wm/lyrics", "lyrics"),
    ("musicbrainz/album id", "musicbrainz_albumid"), ("musicbrainz/artist id", "musicbrainz_artistid"), ("musicbrainz/track id", "musicbrainz_trackid"),
    ("wm/titlesortorder", "titlesort"), ("wm/artistsortorder", "artistsort"), ("wm/albumsortorder", "albumsort"),
    ("wm/albumartistsortorder", "albumartistsort"), ("wm/composersortorder", "composersort"),
];
/// 正式的欄位沒有時才用的：早期的 Windows Media Player 只寫 `WM/GenreID`。
const SPARE: [(&str, &str); 2] = [("wm/genreid", "genre"), ("wm/originalreleasetime", "year")];

/// 一條聲音。
struct Stream {
    /// 這一條的內容加了密
    locked: bool,
    /// `player.rs` 的允許清單裡沒有這種聲音
    foreign: bool,
    tag: u16,
    rate: u32,
    channels: u32,
    bits: u32,
}

impl Stream {
    fn reason(&self) -> Option<&'static str> {
        if self.locked { Some(LOCKED) } else { self.foreign.then_some(FOREIGN) }
    }
}

#[derive(Default)]
struct Head {
    /// 照 mpv 看到的順序；它用第一條
    audio: Option<Stream>,
    dur: f64,
    /// 封包多大；一定都一樣大
    packet: u64,
    /// 有放授權的物件，內容不是空的
    sealed: bool,
    /// 有任何一條標著加密
    marked: bool,
    /// 聲音從哪裡開始；檔頭斷掉、寫壞時是 None
    data: Option<u64>,
}

/// 一個標籤，內容還沒有讀。
struct Item {
    /// 在哪一種物件裡，同名的照這個順序排
    order: u8,
    /// 小寫
    name: String,
    /// 0 文字，1 位元組，2 到 5 是數字
    kind: u16,
    at: u64,
    len: u64,
}

type Each<'a> = dyn FnMut(&mut Src, Item) -> R<()> + 'a;

pub fn is(_src: &mut Src, _at: u64, h: &[u8]) -> R<bool> {
    Ok(h.starts_with(&HEADER))
}

/// 物件寫壞時從下一個接著看；只有檔案讀不到才停。
fn soft(r: R<()>) -> R<()> {
    r.or_else(|e| if e.starts_with(UNREADABLE) { Err(e) } else { Ok(()) })
}

/// 走過檔頭，每個標籤交給 `each`；不要標籤的給 None。
///
/// 走法和 mpv 相同：不看檔頭自己寫的長度，一直走到聲音為止；延伸的那一段直接走進去。這樣看到的聲音順序才會一樣。
fn walk(src: &mut Src, at: u64, mut each: Option<&mut Each>) -> R<Head> {
    let (mut head, mut pos, mut outer, mut steps, mut near, mut jumps) = (Head::default(), at + 30, 0, MAX_STEPS, at, MAX_JUMPS);
    while steps > 0 {
        steps -= 1;
        if pos > near + (30 << 10) {
            (near, jumps) = (pos, jumps - 1);
            if jumps == 0 {
                break;
            }
        }
        let h = src.at(pos, 24)?;
        if h.len() < 24 {
            break;
        }
        let (id, size, left) = (&h[..16], le64(&h, 16)?, src.len - pos);
        if id == DATA {
            head.data = Some(pos + 50);
            break;
        }
        let (body, end) = (pos + 24, pos + size.min(left));
        let mut next = end;
        if size < 24 {
            // 延伸的那一段寫壞了，外面的還可以看
            if pos >= outer {
                break;
            }
            next = std::mem::take(&mut outer);
        } else if id == EXTENSION {
            (outer, next) = (end, pos + 46);
        } else if id == FILE {
            let b = src.at(body, 80)?;
            soft(file(&b, &mut head))?;
        } else if id == STREAM {
            let b = src.at(body, (size - 24).min(160))?;
            head.marked |= le16(&b, 48).is_ok_and(|f| f >> 15 == 1);
            if head.audio.is_none() && b.starts_with(&AUDIO) {
                head.audio = stream(&b).ok();
            }
        } else if id == EXT_STREAM {
            // 語言不同的第二條聲音，它的規格包在這個物件的最後面
            next = embedded(src, body, end, &mut steps)?.unwrap_or(end);
        } else if SEALS.iter().any(|g| id == g) {
            head.sealed |= src.at(body, (size - 24).min(4))?.iter().any(|b| *b != 0);
        } else if let Some(each) = &mut each {
            soft(match id {
                _ if id == CONTENT => content(src, body, end, each),
                _ if id == EXT_CONTENT => extended(src, body, end, &mut steps, each),
                _ if id == METADATA => metadata(src, body, end, 2, &mut steps, each),
                _ if id == LIBRARY => metadata(src, body, end, 3, &mut steps, each),
                _ => Ok(()),
            })?;
        }
        if size > left && next == end {
            break;
        }
        pos = next;
    }
    // Windows Media Player 自己加鎖的檔案，有的只放授權、沒有標旗標
    if let Some(s) = head.audio.as_mut().filter(|_| head.sealed && !head.marked) {
        s.locked = true;
    }
    if let (Some(data), true) = (head.data, head.dur <= 0.0) {
        head.dur = measure(src, data, head.packet)?;
    }
    Ok(head)
}

/// FFmpeg 讀檔頭時會開出幾條：聲音、影片、每一張圖都算一條；數不完、放不下的是 None。
///
/// 超過 127 條，拉進度時它會寫出記憶體的界線（CVE-2026-154752，內附的 mpv 還沒修），所以交給它之前要先數。
/// 一定要和它數的一樣，不能用 `walk`：標籤超出自己的物件時它照讀，讀完才跳回物件的結尾，同一張圖可以被讀進來很多次。
fn crowd(src: &mut Src, at: u64) -> R<Option<usize>> {
    let (mut pos, mut all, mut steps, mut near, mut jumps) = (at + 30, 0, 5 * MAX_STEPS, at, MAX_JUMPS);
    // 每讀一處都算一步；離得遠的另外算
    let mut look = |src: &mut Src, pos: u64, n: u64| -> R<Option<Vec<u8>>> {
        if pos > near + (30 << 10) || pos < near {
            (near, jumps) = (pos, jumps.saturating_sub(1));
        }
        steps -= 1;
        if steps == 0 || jumps == 0 {
            return Ok(None);
        }
        let b = src.at(pos, n)?;
        Ok((b.len() as u64 == n).then_some(b))
    };
    loop {
        let Some(h) = look(src, pos, 24)? else { return Ok(None) };
        let (id, size, body) = (&h[..16], le64(&h, 16)?, pos + 24);
        if id == DATA {
            return Ok(Some(all));
        }
        if size < 24 || size > src.len - pos {
            return Ok(None);
        }
        if id == EXTENSION {
            pos += 46;
            continue;
        }
        if id == EXT_STREAM {
            // 後面接著的就是下一個，不看自己寫的長度
            let Some(b) = look(src, body, 64)? else { return Ok(None) };
            pos = body + 64;
            for (n, head) in [(le16(&b, 60)?, 4), (le16(&b, 62)?, 22)] {
                for _ in 0..n {
                    let Some(h) = look(src, pos, head)? else { return Ok(None) };
                    let len = if head == 4 { u64::from(le16(&h, 2)?) } else { u64::from(le32(&h, 18)?) };
                    pos += head + len;
                }
            }
            continue;
        }
        all += usize::from(id == STREAM);
        if id == EXT_CONTENT || id == METADATA || id == LIBRARY {
            let Some(b) = look(src, body, 2)? else { return Ok(None) };
            let (short, mut at) = (id == EXT_CONTENT, body + 2);
            for _ in 0..le16(&b, 0)? {
                let Some(h) = look(src, at, if short { 2 } else { 12 })? else { return Ok(None) };
                let long = u64::from(le16(&h, if short { 0 } else { 4 })?);
                let long = if short { long.next_multiple_of(2) } else { long };
                at += h.len() as u64;
                let Some(name) = look(src, at, long)? else { return Ok(None) };
                at += long;
                let (kind, len) = if short {
                    let Some(h) = look(src, at, 4)? else { return Ok(None) };
                    at += 4;
                    let (kind, len) = (le16(&h, 0)?, u64::from(le16(&h, 2)?));
                    (kind, if kind == 0 { len.next_multiple_of(2) } else { len })
                } else {
                    (le16(&h, 6)?, u64::from(le32(&h, 8)?))
                };
                match &text(&name)[..] {
                    // 這兩個不看寫的長度，照種類讀
                    "AspectRatioX" | "AspectRatioY" => at += match kind { 2 => if short { 4 } else { 2 }, 3 => 4, 4 => 8, 5 => 2, _ => 0 },
                    name => {
                        if len > src.len.saturating_sub(at) {
                            return Ok(None);
                        }
                        match (kind, name) {
                            (1, "WM/Picture") => all += 1,
                            // 一整個 ID3 標籤，裡面可以有很多張圖
                            (1, "ID3") => {
                                if len > MAX_TEXT * 4 {
                                    return Ok(None);
                                }
                                let Some(b) = look(src, at, len)? else { return Ok(None) };
                                all += b.windows(3).filter(|w| w == b"PIC").count();
                            }
                            _ => {}
                        }
                        at += len;
                    }
                }
            }
        }
        pos += size;
    }
}

fn file(b: &[u8], head: &mut Head) -> R<()> {
    let (play, preroll, flags) = (le64(b, 40)?, u64::from(le32(b, 56)?), le32(b, 64)?);
    // 還在錄的檔案（網路廣播錄下來的都是），長度沒有意義。時間都包含開頭先緩衝的那一段，要扣掉
    let long = if flags & 1 == 1 { 0 } else { play.saturating_sub(preroll * 10_000) };
    (head.dur, head.packet) = (long as f64 / 1e7, u64::from(le32(b, 72)?));
    Ok(())
}

/// WAVEFORMATEX 寫的聲音種類，允許清單裡有沒有；有的話是不是無損。
pub(super) fn known(tag: u16, bits: u16) -> Option<bool> {
    match tag {
        1 => (1..=32).contains(&bits).then_some(true),
        3 => matches!(bits, 32 | 64).then_some(true),
        0x163 | 0xf1ac => Some(true),
        2 | 6 | 7 | 0xa | 0x11 | 0x50 | 0x55 | 0xff | 0x160..=0x162 | 0x1600 | 0x2000 | 0x2001 | 0x4143 | 0x566f | 0x6c75 | 0x706d | 0xa106 => Some(false),
        _ => None,
    }
}

fn stream(b: &[u8]) -> R<Stream> {
    let (flags, w) = (le16(b, 48)?, b.get(54..).unwrap_or_default());
    let mut tag = le16(w, 0)?;
    if tag == 0xfffe {
        tag = le16(w, 24)?;
    }
    let depth = le16(w, 14)?;
    let mut bits = u32::from(depth);
    // Lossless 真正的位元數另外寫，解碼用的是這一個；外面那個是放它的格子多大
    if let (0x163, Ok(n @ 1..=32)) = (tag, le16(w, 18)) {
        bits = n.into();
    }
    Ok(Stream { locked: flags >> 15 == 1, foreign: known(tag, depth).is_none(), tag, rate: le32(w, 4)?, channels: u32::from(le16(w, 2)?), bits: if matches!(tag, 1 | 0x163) { bits } else { 0 } })
}

/// 跳過名稱與附加的設定，看後面有沒有包著一條聲音的規格。
fn embedded(src: &mut Src, body: u64, end: u64, steps: &mut usize) -> R<Option<u64>> {
    let b = src.at(body, 64)?;
    let (Ok(names), Ok(more)) = (le16(&b, 60), le16(&b, 62)) else { return Ok(None) };
    let mut at = body + 64;
    for (n, head) in [(names, 4), (more, 22)] {
        for _ in 0..n {
            let h = src.at(at, head)?;
            if at >= end || h.len() < head as usize || *steps == 0 {
                return Ok(None);
            }
            *steps -= 1;
            at += head + if head == 4 { u64::from(le16(&h, 2)?) } else { u64::from(le32(&h, 18)?) };
        }
    }
    Ok((at + 24 <= end && src.at(at, 16)? == STREAM).then_some(at))
}

/// 最早的標籤：固定五項，沒有名稱。
fn content(src: &mut Src, body: u64, end: u64, each: &mut Each) -> R<()> {
    let b = src.at(body, 10)?;
    let mut at = body + 10;
    for (i, name) in ["title", "author", "copyright"].iter().enumerate() {
        let len = u64::from(le16(&b, i * 2)?);
        if len > end.saturating_sub(at) {
            return fail("標籤不完整");
        }
        each(src, Item { order: 0, name: name.to_string(), kind: 0, at, len })?;
        at += len;
    }
    Ok(())
}

fn extended(src: &mut Src, body: u64, end: u64, steps: &mut usize, each: &mut Each) -> R<()> {
    let (n, mut at) = (le16(&src.at(body, 2)?, 0)?, body + 2);
    for _ in 0..n {
        *steps = steps.checked_sub(1).ok_or("標籤太多")?;
        // 早期的 FFmpeg 把長度少寫了一個位元組，補成雙數
        let long = u64::from(le16(&src.at(at, 2)?, 0)?).next_multiple_of(2);
        let h = src.at(at + 2, long + 4)?;
        let (kind, len) = (le16(&h, long as usize)?, u64::from(le16(&h, long as usize + 2)?));
        let len = if kind == 0 { len.next_multiple_of(2) } else { len };
        at += 6 + long;
        if len > end.saturating_sub(at) {
            return fail("標籤不完整");
        }
        each(src, Item { order: 1, name: text(&h[..long as usize]).to_lowercase(), kind, at, len })?;
        at += len;
    }
    Ok(())
}

fn metadata(src: &mut Src, body: u64, end: u64, order: u8, steps: &mut usize, each: &mut Each) -> R<()> {
    let (n, mut at) = (le16(&src.at(body, 2)?, 0)?, body + 2);
    for _ in 0..n {
        *steps = steps.checked_sub(1).ok_or("標籤太多")?;
        let h = src.at(at, 12)?;
        let (long, kind, len) = (u64::from(le16(&h, 4)?), le16(&h, 6)?, u64::from(le32(&h, 8)?));
        let name = src.at(at + 12, long)?;
        at += 12 + long;
        if len > end.saturating_sub(at) {
            return fail("標籤不完整");
        }
        each(src, Item { order, name: text(&name).to_lowercase(), kind, at, len })?;
        at += len;
    }
    Ok(())
}

/// UTF-16LE；結尾的零不一定有，零後面的是沒清掉的舊內容。
fn text(b: &[u8]) -> String {
    let u: Vec<u16> = b.as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|c| *c != 0).collect();
    String::from_utf16_lossy(&u)
}

/// 檔頭沒有寫長度的：第一個與最後一個封包都有時間，相減就是。看不懂時是 0。
fn measure(src: &mut Src, data: u64, packet: u64) -> R<f64> {
    let count = src.len.saturating_sub(data).checked_div(packet).unwrap_or(0);
    if count == 0 {
        return Ok(0.0);
    }
    let (first, last) = (src.at(data, 40)?, src.at(data + (count - 1) * packet, 40)?);
    Ok(match (sent(&first), sent(&last)) {
        (Ok((from, _)), Ok((to, long))) => to.saturating_add(long).saturating_sub(from) as f64 / 1e3,
        _ => 0.0,
    })
}

/// 一個封包的時間與長度，毫秒。
fn sent(b: &[u8]) -> R<(u32, u32)> {
    let first = *b.first().ok_or("封包不完整")?;
    // 前面可能有一段更正錯誤用的，通常是兩個位元組
    let mut at = if first & 0x80 != 0 { 1 + usize::from(first & 15) } else { 0 };
    let kinds = *b.get(at).ok_or("封包不完整")?;
    at += 2;
    // 封包長度、序號、補白長度，各自可能沒有、一、二、四個位元組
    for shift in [5, 1, 3] {
        at += [0, 1, 2, 4][usize::from(kinds >> shift & 3)];
    }
    Ok((le32(b, at)?, u32::from(le16(b, at + 4)?)))
}

/// 檔頭裡的文字，與檔頭的其他內容。
fn words(src: &mut Src, at: u64) -> R<(Raw, Head)> {
    let (mut found, mut left): (Vec<(u8, &'static str, String)>, _) = (Vec::new(), MAX_TEXT);
    let head = walk(src, at, Some(&mut |src: &mut Src, i: Item| {
        // 正式的名稱優先，其次是照 FLAC 的習慣寫的（`ARRANGER`、`CUESHEET`、`REPLAYGAIN_TRACK_GAIN`）
        let find = |l: &[(&str, &'static str)]| l.iter().find(|x| x.0 == i.name).map(|x| x.1);
        let own = || vorbis::MAP.iter().flat_map(|x| x.1).find(|n| **n == i.name).copied();
        let (order, key) = match find(&NAMES) {
            Some(k) => (i.order, k),
            None => match own().or_else(|| find(&SPARE)) {
                Some(k) => (i.order + 10, k),
                None => return Ok(()),
            },
        };
        if i.len > left || i.kind != 0 && !(matches!(i.kind, 2..=5) && (1..=8).contains(&i.len)) {
            return Ok(());
        }
        left -= i.len;
        let b = src.at(i.at, i.len)?;
        let mut s = if i.kind == 0 { text(&b) } else { b.iter().rev().fold(0u64, |n, x| n << 8 | u64::from(*x)).to_string() };
        match i.name.as_str() {
            // 舊的寫法，從 0 起算
            "wm/track" => s = s.trim().parse::<u32>().map_or(String::new(), |n| (u64::from(n) + 1).to_string()),
            // 也可能是內部的編號，不是給人看的
            "wm/genreid" if s.chars().all(|c| !c.is_alphabetic()) => s.clear(),
            _ => {}
        }
        if !s.trim().is_empty() {
            found.push((order, key, s));
        }
        Ok(())
    }))?;
    found.sort_by_key(|x| x.0);
    recode(&mut found);
    let mut low: HashMap<String, (bool, Vec<String>)> = HashMap::new();
    for (order, key, s) in found {
        let (spare, list) = low.entry(key.into()).or_insert((order >= 10, Vec::new()));
        // 同名的是好幾個值；同一個值常常在兩個地方各寫一次
        if *spare == (order >= 10) && !list.contains(&s) {
            list.push(s);
        }
    }
    Ok((vorbis::pick(low.into_iter().map(|(k, v)| (k, v.1)).collect()), head))
}

/// 舊軟體把 Big5、Shift_JIS 的每個位元組各當成一個字存進來。和 ID3 標成 Latin-1 的欄位一樣，整個檔案一起看，
/// 明顯是別的編碼才換；有一個字是真的中日文，就表示這個檔案沒有這個問題。
fn recode(list: &mut [(u8, &'static str, String)]) {
    let byte = |c: char| u8::try_from(c as u32).ok().or_else(|| Some(WINDOWS_1252.encode(c.encode_utf8(&mut [0; 4]))).filter(|x| !x.2).map(|x| x.0[0]));
    let mut odd: Vec<&mut String> = list.iter_mut().map(|x| &mut x.2).filter(|s| !s.is_ascii()).collect();
    let Some(all) = odd.iter().map(|s| s.chars().map(byte).collect()).collect::<Option<Vec<Vec<u8>>>>() else { return };
    let e = charset::fields(&all, None);
    if e != WINDOWS_1252 {
        odd.iter_mut().zip(&all).for_each(|(s, b)| **s = charset::text(e, b));
    }
}

pub fn read(src: &mut Src, at: u64) -> R<Parsed> {
    let (raw, head) = words(src, at)?;
    let mut p = Parsed { raw, dur: head.dur, ..Default::default() };
    let err = match head.audio {
        _ if head.data.is_none() => Some(CUT),
        _ if crowd(src, at)?.is_none_or(|n| n > MAX_STREAMS) => Some(ODD),
        None => Some(SILENT),
        Some(s) => {
            (p.rate, p.bits) = (s.rate.into(), s.bits.into());
            s.reason().or_else(|| (s.rate == 0).then_some("取樣率不正確"))
        }
    };
    p.err = err.map(str::to_string);
    Ok(p)
}

/// 長度只準到千分之一秒，換算不出剛好幾個取樣，所以 `frames` 一律不給。
pub fn sound(src: &mut Src, at: u64) -> R<Sound> {
    let s = walk(src, at, None)?.audio.ok_or(SILENT)?;
    let codec = match s.tag {
        0x160..=0x162 | 0x0a => Codec::Wma,
        0x163 => Codec::WmaLossless,
        _ => Codec::Other,
    };
    Ok(Sound { codec, rate: s.rate, bits: s.bits, channels: s.channels, ..Default::default() })
}

/// 只辨認，不解鎖。有任何一條標了加密的旗標，就照旗標；都沒有標、卻放著授權的，也是鎖著的（Windows Media Player 10 轉的就有這種）。
/// 空的授權、數位簽章不算數。
pub fn locked(src: &mut Src, at: u64) -> R<Option<&'static str>> {
    let head = walk(src, at, None)?;
    if head.data.is_none() {
        return Ok(Some(CUT));
    }
    if crowd(src, at)?.is_none_or(|n| n > MAX_STREAMS) {
        return Ok(Some(ODD));
    }
    Ok(match head.audio {
        None => Some(SILENT),
        Some(s) => s.reason(),
    })
}

/// 只要文字，比 `read` 寬鬆：聲音看不懂、有一項寫壞時，其他的照樣讀。
pub fn texts(src: &mut Src, at: u64) -> R<Raw> {
    Ok(words(src, at)?.0)
}

/// 內嵌的圖。讀進來之前先問 `out.fits`。
pub fn pictures(src: &mut Src, at: u64, out: &mut Pics) -> R<()> {
    let head = walk(src, at, Some(&mut |src: &mut Src, i: Item| {
        if i.name != "wm/picture" || i.kind != 1 || i.len < 9 {
            return Ok(());
        }
        // 種類、長度、格式、說明、內容
        let b = src.at(i.at, i.len.min(4096))?;
        let skip = |from: usize| b.get(from..)?.as_chunks().0.iter().position(|c| *c == [0, 0]).map(|n| from + n * 2 + 2);
        let from = skip(5).and_then(skip);
        let (at, n) = match from {
            Some(from) => (i.at + from as u64, (i.len - from as u64).min(u64::from(le32(&b, 1)?))),
            // 說明的結尾寫錯，從圖片真正的開頭算起
            None => (i.at, i.len),
        };
        if out.fits(n) {
            let d = src.at(at, n)?;
            match from {
                Some(_) => out.add(b[0].into(), d),
                None if pics::kind(pics::trim(&d)).is_some() => out.add(b[0].into(), pics::trim(&d).to_vec()),
                None => out.torn = true,
            }
        }
        Ok(())
    }))?;
    out.torn |= head.data.is_none();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    const ENCRYPTION: Guid = [0xfb, 0xb3, 0x11, 0x22, 0x23, 0xbd, 0xd2, 0x11, 0xb4, 0xb7, 0, 0xa0, 0xc9, 0x55, 0xfc, 0x6e];
    const SIGNATURE: Guid = [0xfc, 0xb3, 0x11, 0x22, 0x23, 0xbd, 0xd2, 0x11, 0xb4, 0xb7, 0, 0xa0, 0xc9, 0x55, 0xfc, 0x6e];
    const VIDEO: Guid = [0xc0, 0xef, 0x19, 0xbc, 0x4d, 0x5b, 0xcf, 0x11, 0xa8, 0xfd, 0, 0x80, 0x5f, 0x5c, 0x44, 0x2b];

    fn wide(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn object(id: Guid, body: &[u8]) -> Vec<u8> {
        [&id[..], &(body.len() as u64 + 24).to_le_bytes(), body].concat()
    }

    /// 秒數不含先緩衝的 3 秒。
    fn props(seconds: f64, flags: u32) -> Vec<u8> {
        let play = if flags & 1 == 1 { 0 } else { ((seconds + 3.0) * 1e7) as u64 };
        object(FILE, &[&[0; 40][..], &play.to_le_bytes(), &play.to_le_bytes(), &3000u64.to_le_bytes(), &flags.to_le_bytes(), &100u32.to_le_bytes(), &100u32.to_le_bytes(), &[0; 4]].concat())
    }

    fn stream_of(kind: Guid, flags: u16, tag: u16, rate: u32, bits: u16, extra: &[u8]) -> Vec<u8> {
        let w = [&tag.to_le_bytes()[..], &2u16.to_le_bytes(), &rate.to_le_bytes(), &[0; 6], &bits.to_le_bytes(), &(extra.len() as u16).to_le_bytes(), extra].concat();
        object(STREAM, &[&kind[..], &[0; 24], &(w.len() as u32).to_le_bytes(), &[0; 4], &flags.to_le_bytes(), &[0; 4], &w].concat())
    }

    fn wma2(flags: u16) -> Vec<u8> {
        stream_of(AUDIO, flags, 0x161, 44100, 16, &[0; 10])
    }

    fn extend(list: &[Vec<u8>]) -> Vec<u8> {
        let all = list.concat();
        object(EXTENSION, &[&[0; 18][..], &(all.len() as u32).to_le_bytes(), &all].concat())
    }

    fn plain_tags(list: &[&str]) -> Vec<u8> {
        let all: Vec<Vec<u8>> = list.iter().map(|s| wide(s)).collect();
        let sizes: Vec<u8> = (0..5).flat_map(|i| (all.get(i).map_or(0, Vec::len) as u16).to_le_bytes()).collect();
        object(CONTENT, &[sizes, all.concat()].concat())
    }

    fn ext_tags(list: &[(&str, u16, Vec<u8>)]) -> Vec<u8> {
        let all: Vec<Vec<u8>> = list.iter().map(|(k, kind, v)| {
            let k = wide(&format!("{k}\0"));
            [&(k.len() as u16).to_le_bytes()[..], &k, &kind.to_le_bytes(), &(v.len() as u16).to_le_bytes(), v].concat()
        }).collect();
        object(EXT_CONTENT, &[&(list.len() as u16).to_le_bytes()[..], &all.concat()].concat())
    }

    fn library(id: Guid, list: &[(&str, u16, Vec<u8>)]) -> Vec<u8> {
        let all: Vec<Vec<u8>> = list.iter().map(|(k, kind, v)| {
            let k = wide(&format!("{k}\0"));
            [&[0; 4][..], &(k.len() as u16).to_le_bytes(), &kind.to_le_bytes(), &(v.len() as u32).to_le_bytes(), &k, v].concat()
        }).collect();
        object(id, &[&(list.len() as u16).to_le_bytes()[..], &all.concat()].concat())
    }

    /// 說明的字數是單數，圖的開頭不在雙數的位置。
    fn image(kind: u8, d: &[u8]) -> Vec<u8> {
        [&[kind][..], &(d.len() as u32).to_le_bytes(), &wide("image/jpeg\0封面圖\0"), d].concat()
    }

    fn jpeg(n: usize, fill: u8) -> Vec<u8> {
        [&[0xff, 0xd8, 0xff, 0xe0][..], &vec![fill; n]].concat()
    }

    fn header(list: &[Vec<u8>]) -> Vec<u8> {
        let all = list.concat();
        [&HEADER[..], &(all.len() as u64 + 30).to_le_bytes(), &(list.len() as u32).to_le_bytes(), &[1, 2], &all].concat()
    }

    /// 第幾個封包寫在它的時間裡，從 5 秒開始，一個一秒。
    fn file_of(list: &[Vec<u8>]) -> Vec<u8> {
        let packet = |i: u32| {
            let mut p = [&[0x82, 0, 0, 0x09, 0x5d, 7][..], &(5000 + i * 1000).to_le_bytes(), &1000u16.to_le_bytes()].concat();
            p.resize(100, 0x55);
            p
        };
        [header(list), object(DATA, &[0; 26]), (0..8).flat_map(packet).collect()].concat()
    }

    fn parsed(list: &[Vec<u8>]) -> Parsed {
        read(&mut Src::memory(file_of(list)), 0).unwrap()
    }

    fn get(p: &Parsed, k: &str) -> Vec<String> {
        p.raw.get(k).cloned().unwrap_or_default()
    }

    /// 每一種標籤、每一種型別；同名的分散在三個地方，結尾的零有的有、有的沒有。
    #[test]
    fn tags() {
        let s = |t: &str| (0, wide(t));
        let e = |k: &'static str, (kind, v): (u16, Vec<u8>)| (k, kind, v);
        let p = parsed(&[
            extend(&[
                library(LIBRARY, &[e("Author", s("乙\0")), e("Author", s("甲")), e("WM/Genre", s("Pop")), e("WM/Lyrics", s(&"詞".repeat(40_000)))]),
                library(METADATA, &[e("WM/AlbumArtist", s("群星\0舊的內容"))]),
            ]),
            props(12.5, 2), wma2(1),
            ext_tags(&[
                e("WM/AlbumTitle", s("專輯\0")), e("wm/genre", s("Anime\0")), e("WM/Track", (3, vec![0, 0, 0, 0])), e("WM/PartOfSet", (5, vec![2, 0])),
                e("WM/Year", (4, vec![0xd4, 7, 0, 0, 0, 0, 0, 0])), e("WM/OriginalReleaseYear", s("1998")), e("WM/Writer", s("詞人")), e("ARRANGER", s("編曲")),
                e("WM/TitleSortOrder", s("うた")), e("MusicBrainz/Track Id", s("rec")), e("MusicBrainz/Release Track Id", s("rel")), e("WM/Publisher", s("廠牌")),
                e("Label", s("不用的")), e("REPLAYGAIN_Track_Gain", s("-3 dB")), e("CUESHEET", s("FILE \"a\" WAVE\r\n")), e("WM/MCDI", (1, vec![1; 9])), e("WM/GenreID", s("Rock")),
            ]),
            plain_tags(&["歌名 𠮷\0", "甲", "P 2004\0"]),
        ]);
        for (k, v) in [("title", &["歌名 𠮷"][..]), ("artist", &["甲", "乙"]), ("album", &["專輯"]), ("albumartist", &["群星"]), ("genre", &["Anime", "Pop"]),
            ("track", &["1"]), ("disc", &["2"]), ("date", &["1998"]), ("lyricist", &["詞人"]), ("arranger", &["編曲"]), ("title_sort", &["うた"]), ("mb_track", &["rec"]),
            ("label", &["廠牌"]), ("rg_track", &["-3 dB"]), ("cuesheet", &["FILE \"a\" WAVE\r\n"]), ("copyright", &["P 2004"])] {
            assert_eq!(get(&p, k), v, "{k}");
        }
        assert_eq!(get(&p, "lyrics")[0].chars().count(), 40_000);
        assert_eq!((p.dur, p.rate, p.bits, p.err), (12.5, 44100, 0, None));
        // 正式的曲號優先；舊軟體只寫的類型，沒有別的才用
        let p = parsed(&[props(1.0, 2), wma2(1), ext_tags(&[e("WM/Track", (3, vec![9, 0, 0, 0])), e("WM/TrackNumber", s("3/12")), e("WM/GenreID", s("Rock"))])]);
        assert_eq!((get(&p, "track"), get(&p, "genre")), (vec!["3/12".into()], vec!["Rock".into()]));
        assert!(get(&parsed(&[props(1.0, 2), wma2(1), ext_tags(&[e("WM/GenreID", s("107"))])]), "genre").is_empty());
    }

    /// 真正的位元數寫在另外的地方；有損的一律是 0。
    #[test]
    fn formats() {
        for (tag, bits, extra, want) in [
            (0x163, 24, &[24, 0, 3, 0, 0, 0][..], (Codec::WmaLossless, 24)), (0x163, 32, &[24, 0, 3, 0], (Codec::WmaLossless, 24)), (0x163, 16, &[], (Codec::WmaLossless, 16)),
            (0x162, 24, &[24, 0, 3, 0], (Codec::Wma, 0)), (0x160, 16, &[0; 4], (Codec::Wma, 0)), (0x0a, 16, &[0; 46], (Codec::Wma, 0)), (0x55, 0, &[0; 12], (Codec::Other, 0)),
        ] {
            let list = [props(2.0, 2), stream_of(AUDIO, 1, tag, 96000, bits, extra)];
            let (p, s) = (parsed(&list), sound(&mut Src::memory(file_of(&list)), 0).unwrap());
            assert_eq!((s.codec, s.bits, s.rate, s.channels, s.frames), (want.0, want.1, 96000, 2, None), "{tag:x}");
            assert_eq!((p.bits, p.rate, p.dur), (want.1.into(), 96000, 2.0), "{tag:x}");
        }
    }

    /// 圖超過 127 張時，內附的 mpv 拉進度會寫出界，不能交給它。它不管標籤有沒有超出自己的物件：
    /// 十張圖放在二十個物件後面，每個物件都讀一遍，就變成兩百張。
    #[test]
    fn crowds() {
        let pic = || ("WM/Picture", 1, image(3, &jpeg(8, 1)));
        let of = |list: &[Vec<u8>]| locked(&mut Src::memory(file_of(list)), 0).unwrap();
        let many = |n: usize| extend(&[library(LIBRARY, &vec![pic(); n])]);
        assert_eq!((of(&[props(1.0, 2), wma2(1), many(20)]), of(&[props(1.0, 2), wma2(1), many(99)])), (None, None));
        for list in [vec![many(100)], vec![many(60), ext_tags(&vec![pic(); 60])], vec![wma2(1); 100], vec![ext_tags(&[("ID3", 1, b"APIC".repeat(100))])]] {
            assert_eq!(of(&[vec![props(1.0, 2), wma2(1)], list].concat()), Some(ODD));
        }
        // 每個物件的第一項把後面的物件整個包起來，讀完自己那一項，接著讀到的都是同一批圖
        let entries = |list: &[(&str, u16, Vec<u8>)]| library(LIBRARY, list)[26..].to_vec();
        let shared = entries(&vec![pic(); 10]);
        for (depth, why) in [(3, None), (20, Some(ODD))] {
            let mut all = object(LIBRARY, &[0; 2]);
            let long = all.len() as u64 + shared.len() as u64;
            all[16..24].copy_from_slice(&long.to_le_bytes());
            for _ in 0..depth {
                let first = entries(&[("x", 1, all.clone())]);
                let front = first.len() - all.len();
                all = [&LIBRARY[..], &(26 + front as u64).to_le_bytes(), &11u16.to_le_bytes(), &first].concat();
            }
            let mut src = Src::memory(file_of(&[props(1.0, 2), wma2(1), [all, shared.clone()].concat()]));
            assert_eq!((crowd(&mut src, 0).unwrap(), locked(&mut src, 0).unwrap()), (Some(1 + depth * 10), why));
        }
    }

    /// 故意把幾百塊拆得很遠：每一塊都要另外讀一次，網路資料夾上會拖很久，看幾十塊就算了。
    #[test]
    fn scattered() {
        let gap = object([9; 16], &vec![0; 31 << 10]);
        for (n, err) in [(40, None), (400, Some("檔案不完整"))] {
            assert_eq!(parsed(&[vec![gap.clone(); n], vec![props(9.0, 2), wma2(1)]].concat()).err.as_deref(), err, "{n}");
        }
    }

    /// 有標旗標的照旗標：簽章、空的或沒清掉的授權、別條聲音的鎖，都不能誤判。
    #[test]
    fn locks() {
        let license = object(ENCRYPTION, &[&4u32.to_le_bytes()[..], &[7; 4], &4u32.to_le_bytes(), b"DRM\0", &[0; 8]].concat());
        let of = |list: &[Vec<u8>]| locked(&mut Src::memory(file_of(list)), 0).unwrap();
        let text = plain_tags(&["歌名", "演出者"]);
        let (free, lock) = (wma2(1), wma2(1 | 0x8000));
        assert_eq!(of(&[props(9.0, 2), free.clone()]), None);
        assert_eq!(of(&[props(9.0, 2), object(SIGNATURE, &[1; 40]), object(ENCRYPTION, &[0; 16]), free.clone()]), None);
        assert_eq!(of(&[props(9.0, 2), license.clone(), free.clone(), wma2(2 | 0x8000)]), None);
        assert_eq!(of(&[license.clone(), props(9.0, 2), lock.clone(), free.clone()]), Some(LOCKED));
        // Windows Media Player 10 轉的，內容加了密，卻沒有標旗標
        assert_eq!(of(&[license.clone(), props(9.0, 2), free]), Some(LOCKED));
        // 清單裡沒有的聲音、只有影片：先說，不必按了才失敗
        assert_eq!(of(&[props(9.0, 2), stream_of(AUDIO, 1, 0x75, 8000, 0, &[])]), Some(FOREIGN));
        assert_eq!(of(&[props(9.0, 2), stream_of(VIDEO, 1, 0x161, 44100, 16, &[])]), Some(SILENT));
        let list = [text, license, props(9.0, 2), lock];
        let p = parsed(&list);
        assert_eq!((get(&p, "title"), get(&p, "artist"), p.dur, p.rate, p.err.as_deref()), (vec!["歌名".into()], vec!["演出者".into()], 9.0, 44100, Some(LOCKED)));
        // 從外面看：歌名還在，也知道為什麼不能播
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.wma");
        std::fs::write(&p, file_of(&list)).unwrap();
        let t = crate::tags::read(&p);
        assert_eq!((&t["ok"], &t["err"], &t["title"], crate::tags::locked(&p)), (&json!(false), &json!(LOCKED), &json!("歌名"), Some(LOCKED)));
        // 前面疊著標籤，有的後面還有十個位元組的結尾：播放核心認得裡面是什麼，我們也要認得。疊太多的不交出去
        let tag = |flags: u8| [&b"ID3\x04\0"[..], &[flags, 0, 0, 1, 0], &[0; 128], if flags & 0x10 != 0 { &b"3DI\x04\0\x10\0\0\x01\0"[..] } else { &[] }].concat();
        for (before, why) in [(tag(0), LOCKED), (tag(0x10), LOCKED), (tag(0x10).repeat(16), LOCKED), (tag(0).repeat(17), ODD), (vec![0; 7], ODD)] {
            for ext in ["wma", "tak", "tta", "mpc", "aac", "mka"] {
                let p = tmp.path().join(format!("b.{ext}"));
                std::fs::write(&p, [before.clone(), file_of(&list)].concat()).unwrap();
                assert_eq!((crate::tags::locked(&p), crate::tags::front(&p), &crate::tags::read(&p)["ok"]), (Some(why), Err(why), &json!(false)), "{ext} {}", before.len());
            }
        }
    }

    /// 影片裡有好幾條聲音時用第一條，mpv 也是；包在延伸那一段裡面的排在前面。
    #[test]
    fn many_sounds() {
        let (video, a, b) = (stream_of(VIDEO, 1, 0x161, 1, 0, &[]), stream_of(AUDIO, 2, 0x161, 48000, 16, &[0; 10]), stream_of(AUDIO, 3, 0x162, 44100, 24, &[0; 18]));
        assert_eq!(parsed(&[props(1.0, 2), video.clone(), a.clone(), b.clone()]).rate, 48000);
        let p = parsed(&[props(1.0, 2), video.clone()]);
        assert_eq!((p.rate, p.err.as_deref()), (0, Some(SILENT)));
        // 名稱一個、附加的設定一個，後面才是聲音
        let mut inner = vec![0; 64];
        (inner[60], inner[62]) = (1, 1);
        inner.extend([&[0, 0, 4, 0][..], &wide("日文"), &[0; 18], &3u32.to_le_bytes(), &[9; 3], &b].concat());
        let list = [props(1.0, 2), extend(&[object(EXT_STREAM, &[0; 64]), object(EXT_STREAM, &inner), library(METADATA, &[("WM/AlbumTitle", 0, wide("專輯"))])]), a, video];
        let p = parsed(&list);
        assert_eq!((p.rate, get(&p, "album")), (44100, vec!["專輯".into()]));
    }

    /// 錄下來的網路廣播沒有寫長度，看封包的時間；斷在檔頭裡的，文字照樣給。
    #[test]
    fn unfinished() {
        assert_eq!(parsed(&[props(0.0, 9), wma2(1)]).dur, 8.0);
        assert_eq!(parsed(&[props(-3.0, 2), wma2(1)]).dur, 8.0);
        let all = header(&[plain_tags(&["歌名"]), props(5.0, 2), wma2(1), ext_tags(&[("WM/AlbumTitle", 0, wide("專輯")), ("WM/Genre", 0, wide("Pop"))])]);
        let p = read(&mut Src::memory(all[..all.len() - 3].to_vec()), 0).unwrap();
        assert_eq!((get(&p, "title"), get(&p, "album"), get(&p, "genre").len(), p.err.as_deref()), (vec!["歌名".into()], vec!["專輯".into()], 0, Some("檔案不完整")));
        // 延伸的那一段寫壞，外面的歌名還看得到；播放核心不收這種
        let p = parsed(&[extend(&[vec![0; 60]]), props(5.0, 2), wma2(1), plain_tags(&["歌名"])]);
        assert_eq!((get(&p, "title"), p.dur, p.err.as_deref()), (vec!["歌名".into()], 5.0, Some(ODD)));
    }

    /// 舊軟體把 Big5、Shift_JIS 的位元組當成西歐文字存；真的西歐文字、中日文都不能動。
    #[test]
    fn old_encodings() {
        let names = |t: [&str; 3]| { let p = parsed(&[props(1.0, 2), wma2(1), plain_tags(&t[..2]), ext_tags(&[("WM/AlbumTitle", 0, wide(t[2]))])]); ["title", "artist", "album"].map(|k| get(&p, k).concat()) };
        for (e, t) in [(encoding_rs::BIG5, ["愛情的故事", "周華健", "朋友"]), (encoding_rs::SHIFT_JIS, ["桜の季節", "東山奈央", "夏の思い出"])] {
            for latin in [false, true] {
                let odd = t.map(|s| { let b = e.encode(s).0; if latin { b.iter().map(|b| *b as char).collect() } else { WINDOWS_1252.decode_without_bom_handling(&b).0.into_owned() } });
                assert_eq!(names([&odd[0], &odd[1], &odd[2]]), t, "{}", e.name());
            }
        }
        for t in [["Désenchantée", "Mylène Farmer", "L’autre…"], ["Hoppípolla", "Sigur Rós", "Ágætis byrjun"], ["Ÿ", "ÆØÅ", "Å"], ["·R±¡", "周華健", "é"]] {
            assert_eq!(names(t), t);
        }
    }

    #[test]
    fn covers() {
        let (front, back, small) = (jpeg(100_000, 1), jpeg(70_000, 2), jpeg(500, 3));
        let list = [
            extend(&[library(LIBRARY, &[("WM/Picture", 1, image(4, &back)), ("WM/Picture", 1, image(3, &front))])]),
            props(1.0, 2), wma2(1), ext_tags(&[("WM/Picture", 1, image(0, &small)), ("WM/AlbumTitle", 0, wide("專輯"))]),
        ];
        let mut out = Pics::default();
        pictures(&mut Src::memory(file_of(&list)), 0, &mut out).unwrap();
        assert!(!out.torn);
        assert_eq!(out.sorted(), [front.clone(), back, small]);
        assert_eq!(get(&parsed(&list), "album"), ["專輯"]);
        // 自己寫的長度太大、說明沒有結尾
        for bad in [[&[3, 0xff, 0xff, 0xff, 0x7f][..], &[0; 4], &front].concat(), [&[3, 0, 0, 0, 0][..], &[b'a'; 200], &front].concat()] {
            let mut out = Pics::default();
            pictures(&mut Src::memory(file_of(&[extend(&[library(LIBRARY, &[("WM/Picture", 1, bad)])]), props(1.0, 2), wma2(1)])), 0, &mut out).unwrap();
            assert_eq!(out.sorted(), std::slice::from_ref(&front));
        }
    }

    /// 讀文字、看有沒有鎖時跳過大圖；太大的圖不讀進來。
    #[cfg(target_os = "linux")]
    #[test]
    fn huge_cover_is_not_read() {
        use std::io::{Seek, SeekFrom, Write};
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.wma");
        // 中間是空的 100 MB
        let hole = 100u64 << 20;
        let mut value = image(3, &[]);
        value[1..5].copy_from_slice(&(hole as u32).to_le_bytes());
        let len = value.len();
        let mut inner = library(LIBRARY, &[("WM/Picture", 1, value)]);
        let n = inner.len() as u64 + hole;
        inner[16..24].copy_from_slice(&n.to_le_bytes());
        inner[34..38].copy_from_slice(&((len as u64 + hole) as u32).to_le_bytes());
        let mut ext = extend(&[inner]);
        let n = ext.len() as u64 + hole;
        ext[16..24].copy_from_slice(&n.to_le_bytes());
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(&header(&[ext])).unwrap();
        f.seek(SeekFrom::Current(hole as i64)).unwrap();
        f.write_all(&file_of(&[plain_tags(&["歌名"]), props(7.0, 2), wma2(1)])[30..]).unwrap();
        drop(f);
        let count = || std::fs::read_to_string("/proc/thread-self/io").unwrap().lines().find_map(|l| l.strip_prefix("rchar: ")?.parse::<u64>().ok()).unwrap();
        let a = count();
        let t = read(&mut Src::open(&p).unwrap(), 0).unwrap();
        assert_eq!((get(&t, "title"), t.dur, locked(&mut Src::open(&p).unwrap(), 0).unwrap()), (vec!["歌名".into()], 7.0, None));
        let mut out = Pics::default();
        pictures(&mut Src::open(&p).unwrap(), 0, &mut out).unwrap();
        assert!(out.big && count() - a < 1 << 20, "{}", count() - a);
    }

    /// 隨機改、截斷、插入：不能當掉，也不能卡住。
    #[test]
    fn damaged() {
        let list = [
            extend(&[object(EXT_STREAM, &[&[0; 64][..], &wma2(1)].concat()), library(METADATA, &[("WM/AlbumArtist", 0, wide("群星"))]), library(LIBRARY, &[("WM/Picture", 1, image(3, &jpeg(300, 1))), ("Author", 0, wide("乙"))])]),
            props(9.0, 0), wma2(1), plain_tags(&["歌名", "甲"]), ext_tags(&[("WM/Track", 3, vec![1, 0, 0, 0]), ("WM/Picture", 1, image(3, &jpeg(50, 1))), ("WM/Year", 0, wide("2004"))]),
        ];
        let good = file_of(&list);
        let mut seed = 0x1234_5678_9abc_def1u64;
        let mut roll = |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed % n as u64) as usize };
        for round in 0..10_000 {
            let mut b = good.clone();
            for _ in 0..=roll(6) {
                let i = roll(b.len());
                match roll(8) {
                    0 => b.truncate(i + 1),
                    1 => { let n = roll(40); b.splice(i..i, (0..n).map(|k| k as u8)); }
                    2 => { let end = (i + 8).min(b.len()); b[i..end].fill(0xff); }
                    _ => b[i] = roll(256) as u8,
                }
            }
            let t = Instant::now();
            let mut src = Src::memory(b);
            let _ = (read(&mut src, 0), sound(&mut src, 0), locked(&mut src, 0), texts(&mut src, 0));
            let _ = pictures(&mut src, 0, &mut Pics::default());
            assert!(t.elapsed() < Duration::from_millis(500), "{round}");
        }
    }
}
