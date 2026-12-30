//! 標籤放錯地方、外殼寫壞時的找法。圖和文字用同一套，圖找得到的地方，文字也找得到。
//!
//! 文字只在原本的讀法什麼都沒讀到時才用這裡的；讀得到的檔案，結果一個字都不會變。
use super::reader::*;
use super::{asf, clean, id3, mkv, mp4, other, vorbis, Raw};
use std::path::Path;

/// 區塊數量上限，避免做壞的檔案拖住掃描。
const MAX_CHUNKS: usize = 10_000;

/// 要找的東西：走到一個標籤時怎麼讀。
pub trait Want {
    /// 回傳標籤結束的位置；沒有標籤時是 None。
    fn id3(&mut self, src: &mut Src, at: u64) -> R<Option<u64>>;
    fn flac(&mut self, src: &mut Src, at: u64) -> R<()>;
    fn ogg(&mut self, src: &mut Src) -> R<()>;
    fn mp4(&mut self, src: &mut Src, at: u64) -> R<()>;
    fn ape(&mut self, src: &mut Src) -> R<()>;
    fn asf(&mut self, src: &mut Src, at: u64) -> R<()>;
    fn mkv(&mut self, src: &mut Src, at: u64) -> R<()>;
    /// 有一段看不懂
    fn torn(&mut self) {}
}

/// 畫面上看得到的欄位；有任何一個就算讀得到文字。
pub const SHOWN: [&str; 18] = ["title", "artist", "album", "albumartist", "composer", "lyricist", "arranger", "genre", "label", "catalog", "isrc",
                           "track", "disc", "date", "copyright", "mb_album", "mb_artist", "mb_track"];

pub fn has_text(raw: &Raw) -> bool {
    SHOWN.iter().any(|k| raw.get(k).is_some_and(|v| !clean(v).is_empty()))
}

/// 找到的文字；先找到的優先，後面的只補還沒有的欄位。
#[derive(Default)]
struct Texts(Raw);

impl Texts {
    fn add(&mut self, raw: Raw) {
        for (k, v) in raw {
            // 控制字元、沒有定義的字不會出現在歌名裡，多半是讀到不是文字的地方；歌詞與 CUE 有換行
            let odd = |c: char| c.is_control() || matches!(c, '\u{e000}'..='\u{f8ff}') || c as u32 & 0xfffe == 0xfffe;
            let v: Vec<String> = clean(&v).into_iter().filter(|s| matches!(k, "lyrics" | "cuesheet") || !s.chars().any(odd)).collect();
            if !v.is_empty() {
                self.0.entry(k).or_insert(v);
            }
        }
    }

    fn named(&self) -> bool {
        ["title", "artist", "album"].iter().any(|k| self.0.contains_key(k))
    }
}

impl Want for Texts {
    fn id3(&mut self, src: &mut Src, at: u64) -> R<Option<u64>> {
        let Some((raw, end)) = id3::texts(src, at)? else { return Ok(None) };
        self.add(raw);
        Ok(Some(end))
    }
    fn flac(&mut self, src: &mut Src, at: u64) -> R<()> {
        vorbis::flac_texts(src, at).map(|r| self.add(r))
    }
    fn ogg(&mut self, src: &mut Src) -> R<()> {
        vorbis::ogg_texts(src).map(|r| self.add(r))
    }
    fn mp4(&mut self, src: &mut Src, at: u64) -> R<()> {
        mp4::texts(src, at).map(|r| self.add(r))
    }
    fn ape(&mut self, src: &mut Src) -> R<()> {
        other::texts(src).map(|r| self.add(r))
    }
    fn asf(&mut self, src: &mut Src, at: u64) -> R<()> {
        asf::texts(src, at).map(|r| self.add(r))
    }
    fn mkv(&mut self, src: &mut Src, at: u64) -> R<()> {
        mkv::texts(src, at).map(|r| self.add(r))
    }
}

pub fn texts(path: &Path, old: bool) -> R<Raw> {
    let mut src = Src::open(path).map_err(unread)?;
    src.old = old;
    let mut out = Texts::default();
    whole(&mut src, &mut out)?;
    if !out.named() {
        for at in id3::astray(&mut src)? {
            out.id3(&mut src, at)?;
        }
    }
    if !out.named() {
        // 只有 30 個位元組，會被切斷，所以放最後
        out.add(id3::old_texts(&mut src)?);
    }
    Ok(out.0)
}

/// 讀不到檔案要往外傳，內容看不懂只記下來。
fn soft(r: R<()>, out: &mut impl Want) -> R<()> {
    match r {
        Err(e) if e.starts_with(UNREADABLE) => Err(e),
        r => {
            if r.is_err() {
                out.torn();
            }
            Ok(())
        }
    }
}

pub fn whole(src: &mut Src, out: &mut impl Want) -> R<()> {
    // 標籤可能疊好幾個，也可能放在 FLAC、WAV 的前面
    let mut at = 0;
    for _ in 0..16 {
        let Some(next) = out.id3(src, at)? else { break };
        at = next;
    }
    let mut h = src.at(at, 128)?;
    if at > 0 && !h.starts_with(b"fLaC") {
        // 標籤和聲音之間偶爾還有空白
        let gap = src.at(at, 32 << 10)?;
        let n = gap.iter().take_while(|b| **b == 0).count();
        if gap[n..].starts_with(b"fLaC") || gap[n..].starts_with(b"RIFF") {
            at += n as u64;
            h = src.at(at, 128)?;
        }
    }
    let r = if h.starts_with(b"fLaC") {
        out.flac(src, at + 4)
    } else if h.starts_with(b"OggS") {
        out.ogg(src)
    } else if h.starts_with(b"RIFF") || h.starts_with(b"RF64") {
        chunks(src, at + 12, 8, true, out)
    } else if h.starts_with(b"FORM") {
        chunks(src, at + 12, 8, false, out)
    } else if h.starts_with(b"FRM8") {
        chunks(src, at + 16, 12, false, out)
    } else if h.starts_with(b"DSD ") {
        match le64(&h, 20) {
            Ok(tag) if tag > 0 => out.id3(src, tag).map(drop),
            _ => Ok(()),
        }
    } else if h.get(4..8).is_some_and(|n| [b"ftyp", b"free", b"skip", b"wide", b"moov", b"mdat"].iter().any(|k| n == *k)) {
        out.mp4(src, at)
    } else if src.new && asf::is(src, at, &h)? {
        out.asf(src, at)
    } else if src.new && mkv::is(src, at, &h)? {
        out.mkv(src, at)
    } else {
        Ok(())
    };
    soft(r, out)?;
    let r = out.ape(src);
    soft(r, out)
}

/// 走過 WAV、AIFF、DFF 的每個區塊找 `id3 `。外層的長度常常沒更新，一直看到檔尾。
fn chunks(src: &mut Src, mut at: u64, head: u64, little: bool, out: &mut impl Want) -> R<()> {
    let (mut long, mut odd) = (None, false);
    for _ in 0..MAX_CHUNKS {
        let mut h = src.at(at, head)?;
        // 兩個區塊之間偶爾有一段空白
        if h.starts_with(&[0; 4]) {
            let gap = src.at(at, 4096)?;
            at += gap.iter().take_while(|b| **b == 0).count() as u64;
            h = src.at(at, head)?;
        }
        // 長度是單數時應該補一格，有些軟體沒有補
        if odd {
            let before = src.at(at - 1, head)?;
            if named(&before) && (!named(&h) || before[..3].eq_ignore_ascii_case(b"id3")) {
                (at, h) = (at - 1, before);
            }
        }
        // 接在最後面、沒有包成區塊的標籤
        if h.starts_with(b"ID3") && h.get(3).is_some_and(|v| (2..=4).contains(v)) {
            return out.id3(src, at).map(drop);
        }
        if h.len() < head as usize || !named(&h) {
            break;
        }
        let mut size = match (head, little) {
            (12, _) => be64(&h, 4)?,
            (_, true) => le32(&h, 4)? as u64,
            _ => be32(&h, 4)? as u64,
        };
        let start = at + head;
        match &h[..4] {
            // 超過 4 GB 的 WAV：真正的長度寫在這裡
            b"ds64" => long = le64(&src.at(start, 16)?, 8).ok(),
            b"data" if size == u32::MAX as u64 => size = long.unwrap_or(size),
            id if id[..3].eq_ignore_ascii_case(b"id3") => drop(out.id3(src, start)?),
            _ => {}
        }
        odd = size & 1 == 1;
        at = start.saturating_add(size).saturating_add(size & 1);
    }
    Ok(())
}

fn named(h: &[u8]) -> bool {
    h.len() >= 4 && h[..4].iter().all(|b| (b' '..=b'~').contains(b))
}
