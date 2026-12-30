//! 使用 Vorbis comment 的格式：FLAC、Ogg Vorbis、Opus、Ogg FLAC。
use super::reader::*;
use super::pics::Pics;
use super::{clean, Parsed, Raw};
use std::collections::HashMap;

pub const MAP: &[(&str, &[&str])] = &[
    ("title", &["title"]), ("artist", &["artist"]), ("album", &["album"]),
    ("albumartist", &["albumartist", "album artist", "album_artist"]), ("composer", &["composer"]),
    ("lyricist", &["lyricist", "writer"]), ("arranger", &["arranger"]), ("track", &["tracknumber", "track"]),
    ("disc", &["discnumber", "disc"]), ("genre", &["genre"]), ("label", &["organization", "label", "publisher"]),
    ("isrc", &["isrc"]), ("copyright", &["copyright"]), ("catalog", &["catalognumber"]),
    ("date", &["originalyear", "date", "year"]), ("mb_album", &["musicbrainz_albumid"]),
    ("mb_artist", &["musicbrainz_artistid"]), ("mb_track", &["musicbrainz_trackid"]),
    ("lyrics", &["lyrics", "unsyncedlyrics", "unsynced lyrics"]), ("cuesheet", &["cuesheet"]),
    ("rg_track", &["replaygain_track_gain"]), ("rg_track_peak", &["replaygain_track_peak"]),
    ("rg_album", &["replaygain_album_gain"]), ("rg_album_peak", &["replaygain_album_peak"]),
    ("r128_track", &["r128_track_gain"]), ("r128_album", &["r128_album_gain"]),
    // 排序用的寫法，多半是假名或羅馬字；只給 `sorts` 用
    ("title_sort", &["titlesort"]), ("artist_sort", &["artistsort"]), ("album_sort", &["albumsort"]),
    ("albumartist_sort", &["albumartistsort"]), ("composer_sort", &["composersort"]),
];

/// 每個欄位取第一個有內容的寫法。
pub fn pick(mut low: HashMap<String, Vec<String>>) -> Raw {
    let mut r = Raw::new();
    for (k, names) in MAP {
        if let Some(n) = names.iter().find(|n| low.get(**n).is_some_and(|v| !clean(v).is_empty())) {
            r.insert(k, low.remove(*n).unwrap_or_default());
        }
    }
    r
}

/// 逐項讀取註解；`get` 依序取出指定長度的內容。
fn comment(mut get: impl FnMut(u64, bool) -> R<Vec<u8>>) -> R<Raw> {
    let n = le32(&get(4, true)?, 0)?;
    get(n as u64, false)?;
    let count = le32(&get(4, true)?, 0)?;
    let mut low: HashMap<String, Vec<String>> = HashMap::new();
    for _ in 0..count {
        let n = le32(&get(4, true)?, 0)?;
        let b = get(n as u64, true)?;
        let s = String::from_utf8_lossy(&b);
        let Some((k, v)) = s.split_once('=') else { continue };
        if !k.is_empty() && k.chars().all(|c| !c.is_ascii() || (' '..='}').contains(&c)) {
            low.entry(k.to_ascii_lowercase()).or_default().push(v.to_string());
        }
    }
    Ok(pick(low))
}

fn from_memory(data: &[u8], framing: bool) -> R<Raw> {
    let mut at = 0usize;
    let raw = comment(|n, _| {
        let b = data.get(at..at.saturating_add(n as usize)).ok_or("註解不完整")?;
        at += n as usize;
        Ok(b.to_vec())
    })?;
    if framing && data.get(at).is_none_or(|b| b & 1 == 0) {
        return fail("註解不完整");
    }
    Ok(raw)
}

/// 取樣率、位元數、總取樣數。
pub(super) fn stream_info(b: &[u8]) -> R<(i64, i64, u64)> {
    let x = be64(b, 10)?;
    if b.len() < 34 {
        return fail("STREAMINFO 不完整");
    }
    let rate = (x >> 44) as i64;
    if rate == 0 {
        return fail("取樣率不正確");
    }
    Ok((rate, (x >> 36 & 0x1f) as i64 + 1, x & 0xf_ffff_ffff))
}

pub fn flac(src: &mut Src) -> R<Parsed> {
    let h = src.at(0, 10)?;
    let mut at = 4;
    if h.starts_with(b"ID3") && h.len() == 10 {
        let n = super::id3::padded(&h[6..]) as u64;
        if src.at(n + 10, 4)? != b"fLaC" {
            return fail("不是 FLAC");
        }
        at = n + 14;
    } else if !h.starts_with(b"fLaC") {
        return fail("不是 FLAC");
    }
    let (mut info, mut raw, mut once) = (None, None, [false; 128]);
    loop {
        let h = src.exact(at, 4)?;
        let (kind, last, size) = (h[0] & 0x7f, h[0] & 0x80 != 0, (be32(&h, 0)? & 0xff_ffff) as u64);
        at += 4;
        match kind {
            // 有些軟體會把註解和圖片的長度寫錯，依內容自己的長度走
            4 => {
                let mut pos = at;
                let r = comment(|n, keep| {
                    if n > src.len.saturating_sub(pos) {
                        return fail("註解不完整");
                    }
                    let b = if keep { src.exact(pos, n)? } else { Vec::new() };
                    pos += n;
                    Ok(b)
                })?;
                raw.get_or_insert(r);
                at = pos;
            }
            6 => {
                at += 4;
                for _ in 0..2 {
                    let n = be32(&src.exact(at, 4)?, 0)? as u64;
                    at += 4 + n;
                }
                let n = be32(&src.exact(at, 20)?, 16)? as u64;
                at += 20;
                if n > src.len.saturating_sub(at) {
                    return fail("圖片不完整");
                }
                at += n;
            }
            _ => {
                if size > src.len.saturating_sub(at) {
                    return fail("檔案不完整");
                }
                if kind == 0 && info.is_none() {
                    info = Some(stream_info(&src.exact(at, size)?)?);
                }
                if matches!(kind, 3 | 5) && std::mem::replace(&mut once[kind as usize], true) {
                    return fail("區塊重複");
                }
                at += size;
            }
        }
        if last {
            break;
        }
    }
    let (rate, bits, n) = info.ok_or("沒有 STREAMINFO")?;
    Ok(Parsed { raw: raw.unwrap_or_default(), dur: n as f64 / rate as f64, rate, bits, ..Default::default() })
}

/// 註解從 `at` 開始，寫壞時讀得到幾項算幾項。
fn some_comment(src: &mut Src, mut at: u64) -> Raw {
    let mut low: HashMap<String, Vec<String>> = HashMap::new();
    let mut left = 4u64 << 20;
    let mut run = || -> R<()> {
        at += 4 + le32(&src.exact(at, 4)?, 0)? as u64;
        let count = le32(&src.exact(at, 4)?, 0)?;
        at += 4;
        for _ in 0..count.min(10_000) {
            let n = le32(&src.exact(at, 4)?, 0)? as u64;
            at += 4;
            if n > src.len.saturating_sub(at) {
                return fail("註解不完整");
            }
            // 用文字寫的圖很大，不必讀
            if n <= left && n < 1 << 20 {
                left -= n;
                let b = src.exact(at, n)?;
                if let Some((k, v)) = std::str::from_utf8(&b).ok().and_then(|s| s.split_once('=')) {
                    low.entry(k.to_ascii_lowercase()).or_default().push(v.to_string());
                }
            }
            at += n;
        }
        Ok(())
    };
    let _ = run();
    pick(low)
}

/// 前面的區塊寫壞時跳過，找得到註解就好。
pub fn flac_texts(src: &mut Src, mut at: u64) -> R<Raw> {
    for _ in 0..10_000 {
        let h = src.exact(at, 4)?;
        let (kind, last, size) = (h[0] & 0x7f, h[0] & 0x80 != 0, (be32(&h, 0)? & 0xff_ffff) as u64);
        if kind == 4 {
            return Ok(some_comment(src, at + 4));
        }
        if last || kind == 0x7f {
            break;
        }
        at += 4 + size;
    }
    Ok(Raw::new())
}

/// 圖片區塊的內容從 `at` 開始。圖片長度寫錯時，讀到區塊或檔案的結尾為止。
fn picture(src: &mut Src, mut at: u64, size: u64, out: &mut Pics) -> R<u64> {
    let kind = be32(&src.exact(at, 4)?, 0)?;
    at += 4;
    for _ in 0..2 {
        let n = be32(&src.exact(at, 4)?, 0)? as u64;
        at += 4 + n;
    }
    let n = be32(&src.exact(at, 20)?, 16)? as u64;
    at += 20;
    let left = src.len.saturating_sub(at);
    let n = if n > left { size.min(left) } else { n };
    if out.fits(n) {
        out.add(kind, src.at(at, n)?);
    }
    Ok(at + n)
}

pub fn flac_pictures(src: &mut Src, mut at: u64, out: &mut Pics) -> R<()> {
    let mut bad = false;
    for _ in 0..10_000 {
        let h = src.exact(at, 4)?;
        let (kind, last, size) = (h[0] & 0x7f, h[0] & 0x80 != 0, (be32(&h, 0)? & 0xff_ffff) as u64);
        at += 4;
        let end = at + size;
        let next = match kind {
            4 => comment_pictures(src, at, out),
            6 => picture(src, at, size, out),
            _ => Ok(end),
        };
        // 依內容自己的長度走，看不懂才用區塊的長度；圖片可能比區塊寫得下的還大
        at = match next {
            Err(e) if e.starts_with(UNREADABLE) => return Err(e),
            Err(_) => {
                bad = true;
                end
            }
            Ok(n) => n,
        };
        // 0xff 是聲音的開頭：前面的長度寫錯，或沒標出最後一塊
        if last || kind == 0x7f {
            break;
        }
    }
    if bad { fail("標籤不完整") } else { Ok(()) }
}

/// 註解裡用文字寫的圖：Ogg 與 Opus 都是這樣放。回傳註解結束的位置。
fn comment_pictures(src: &mut Src, mut at: u64, out: &mut Pics) -> R<u64> {
    let len = |src: &mut Src, at: &mut u64| -> R<u64> {
        let n = le32(&src.exact(*at, 4)?, 0)? as u64;
        *at += 4;
        Ok(n)
    };
    at += len(src, &mut at)?;
    for _ in 0..len(src, &mut at)? {
        let n = len(src, &mut at)?;
        if n > src.len.saturating_sub(at) {
            return fail("註解不完整");
        }
        let name = src.at(at, n.min(32))?.to_ascii_lowercase();
        if name.starts_with(b"metadata_block_picture=") || name.starts_with(b"coverart=") {
            // 用文字寫會長三分之一
            if out.fits(n / 4 * 3) {
                written(&src.exact(at, n)?, out);
            }
        }
        at += n;
    }
    Ok(at)
}

fn written(line: &[u8], out: &mut Pics) {
    use base64::{alphabet::STANDARD, engine::*, Engine};
    // 有些軟體少寫結尾的等號，或中間換行
    let loose = GeneralPurpose::new(&STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true));
    let Some(i) = line.iter().position(|b| *b == b'=') else { return };
    let text: Vec<u8> = line[i + 1..].iter().copied().filter(|b| !b.is_ascii_whitespace() && *b != 0)
        .map(|b| match b { b'-' => b'+', b'_' => b'/', b => b }).collect();
    // 「data:image/jpeg;base64,」後面才是內容
    let text = text.rsplit(|b| *b == b',').next().unwrap_or_default();
    let Ok(d) = loose.decode(text) else {
        out.torn = true;
        return;
    };
    if line[..i].eq_ignore_ascii_case(b"coverart") {
        return out.add(0, d);
    }
    let field = |at: usize| be32(&d, at).ok().map(|n| n as usize);
    let inner = || {
        let mime = 8usize.checked_add(field(4)?)?;
        let at = mime.checked_add(4)?.checked_add(field(mime)?)?.checked_add(20)?;
        Some((field(0)? as u32, d.get(at..at.saturating_add(field(at - 4)?).min(d.len()))?.to_vec()))
    };
    match inner() {
        Some((kind, data)) => out.add(kind, data),
        // 有些軟體直接放圖片，沒有外層
        None if super::pics::kind(&d).is_some() => out.add(0, d),
        None => out.torn = true,
    }
}

/// 註解封包，去掉開頭的格式名稱。
fn ogg_comment(src: &mut Src) -> R<Src> {
    let head = page(src, 0)?;
    let one = head.packets.first().map(Vec::as_slice).unwrap_or_default();
    let (magic, skip): (&[u8], usize) = if one.starts_with(b"OpusHead") { (b"OpusTags", 8) } else if one.starts_with(b"\x7fFLAC") { (b"", 4) } else { (b"", 7) };
    let data = second(src, &head, magic)?;
    Ok(Src::memory(data.get(skip..).unwrap_or_default().to_vec()))
}

pub fn ogg_pictures(src: &mut Src, out: &mut Pics) -> R<()> {
    comment_pictures(&mut ogg_comment(src)?, 0, out).map(drop)
}

pub fn ogg_texts(src: &mut Src) -> R<Raw> {
    Ok(some_comment(&mut ogg_comment(src)?, 0))
}

// ---------- Ogg ----------

pub(super) struct Page {
    flags: u8,
    pos: i64,
    serial: u32,
    pub packets: Vec<Vec<u8>>,
    complete: bool,
    next: u64,
}

pub(super) fn page(src: &mut Src, at: u64) -> R<Page> {
    let h = src.exact(at, 27)?;
    if &h[..4] != b"OggS" || h[4] != 0 {
        return fail("Ogg 分頁不正確");
    }
    let lacing = src.exact(at + 27, h[26] as u64)?;
    let mut sizes = Vec::new();
    let mut total = 0u64;
    for c in &lacing {
        total += *c as u64;
        if *c < 255 {
            sizes.push(total);
            total = 0;
        }
    }
    let complete = total == 0;
    if !complete {
        sizes.push(total);
    }
    let mut at = at + 27 + lacing.len() as u64;
    let mut packets = Vec::new();
    for n in sizes {
        packets.push(src.exact(at, n)?);
        at += n;
    }
    Ok(Page { flags: h[5], pos: le64(&h, 6)? as i64, serial: le32(&h, 14)?, packets, complete, next: at })
}

/// 找到以 `magic` 開頭的第一頁。
fn first(src: &mut Src, magic: &[u8]) -> R<Page> {
    let mut at = 0;
    loop {
        let p = page(src, at)?;
        if p.packets.first().ok_or("Ogg 分頁是空的")?.starts_with(magic) {
            return if p.flags & 2 != 0 { Ok(p) } else { fail("Ogg 串流沒有開頭") };
        }
        at = p.next;
    }
}

/// 接在檔頭後面的註解封包，可能跨好幾頁。
fn second(src: &mut Src, head: &Page, magic: &[u8]) -> R<Vec<u8>> {
    let (mut at, mut out, mut started) = (head.next, Vec::new(), false);
    loop {
        let p = page(src, at)?;
        at = p.next;
        let one = p.packets.first().map(Vec::as_slice).unwrap_or_default();
        if p.serial != head.serial || (!started && !one.starts_with(magic)) {
            continue;
        }
        started = true;
        out.extend_from_slice(one);
        if p.complete || p.packets.len() > 1 {
            return Ok(out);
        }
    }
}

/// 最後一頁的位置，用來算長度。
fn last(src: &mut Src, serial: u32) -> R<i64> {
    let from = src.len.saturating_sub(65536);
    let tail = src.at(from, 65536)?;
    let i = tail.windows(4).rposition(|w| w == b"OggS").ok_or("找不到最後一頁")?;
    let mut best = None;
    if let Ok(p) = page(src, from + i as u64) {
        if p.serial == serial && p.pos != -1 {
            if p.flags & 4 != 0 {
                return Ok(p.pos);
            }
            best = Some(p.pos);
        }
    }
    let mut at = 0;
    while let Ok(p) = page(src, at) {
        at = p.next;
        if p.serial == serial {
            if p.pos != -1 {
                best = Some(p.pos);
            }
            if p.flags & 4 != 0 {
                break;
            }
        }
    }
    best.ok_or_else(|| "找不到最後一頁".into())
}

pub fn ogg_vorbis(src: &mut Src) -> R<Parsed> {
    let head = first(src, b"\x01vorbis")?;
    let rate = le32(&head.packets[0], 12)?;
    if rate == 0 || head.packets[0].len() < 28 {
        return fail("Vorbis 檔頭不正確");
    }
    let data = second(src, &head, b"")?;
    let raw = from_memory(data.get(7..).unwrap_or_default(), true)?;
    Ok(Parsed { raw, dur: last(src, head.serial)? as f64 / rate as f64, rate: rate as i64, ..Default::default() })
}

pub fn ogg_opus(src: &mut Src) -> R<Parsed> {
    let head = first(src, b"OpusHead")?;
    let b = &head.packets[0];
    let skip = le16(b, 10)?;
    if b.len() < 19 || b[8] >> 4 != 0 {
        return fail("Opus 檔頭不正確");
    }
    let data = second(src, &head, b"OpusTags")?;
    let raw = from_memory(&data[8..], false)?;
    Ok(Parsed { raw, dur: (last(src, head.serial)? as f64 - skip as f64) / 48000.0, ..Default::default() })
}

pub fn ogg_flac(src: &mut Src) -> R<Parsed> {
    let head = first(src, b"\x7fFLAC")?;
    let b = &head.packets[0];
    if b.get(5..7) != Some(&[1, 0]) || b.get(9..13) != Some(b"fLaC") {
        return fail("Ogg FLAC 檔頭不正確");
    }
    let (rate, bits, n) = stream_info(b.get(17..).unwrap_or_default())?;
    let data = second(src, &head, b"")?;
    let raw = from_memory(data.get(4..).unwrap_or_default(), false)?;
    let n = if n > 0 { n as f64 } else { last(src, head.serial)? as f64 };
    Ok(Parsed { raw, dur: n / rate as f64, rate, bits, ..Default::default() })
}
