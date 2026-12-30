//! 音檔裡的內嵌圖。和讀文字的規則分開：標籤寫壞、聲音認不出來時，圖還是盡量找。
//! 依內容判斷格式，不看副檔名；只有檔案本身讀不到才是 Err。
use super::reader::*;
use super::{asf, id3, loose, mkv, mp4, other, vorbis};
use std::path::Path;

/// 一張圖的上限，和資料夾裡的圖相同；封面不會這麼大，讀進來只會耗盡記憶體。
pub const MAX_IMAGE: u64 = 64 << 20;
/// 一個檔案裡最多看幾張，合計最多多大。
const MAX_PICS: usize = 40;
const MAX_ALL: u64 = 128 << 20;
/// 找到的圖：（種類, 內容）。3 是正面封面。
#[derive(Default)]
pub struct Pics {
    list: Vec<(u32, Vec<u8>)>,
    total: u64,
    /// 標籤有一段看不懂
    pub torn: bool,
    /// 有圖太大沒有讀
    pub big: bool,
}

impl Pics {
    pub fn broken() -> Self {
        Pics { torn: true, ..Default::default() }
    }

    pub fn add(&mut self, kind: u32, data: Vec<u8>) {
        if self.fits(data.len() as u64) && !data.is_empty() {
            self.total += data.len() as u64;
            self.list.push((kind, data));
        }
    }

    /// 還放得下這麼長的圖嗎；讀進來之前先問。
    pub fn fits(&mut self, n: u64) -> bool {
        let ok = n <= MAX_IMAGE && self.total + n <= MAX_ALL;
        self.big |= !ok;
        ok && self.list.len() < MAX_PICS
    }

    /// 正面封面優先，其他照原本的順序。
    pub fn sorted(mut self) -> Vec<Vec<u8>> {
        self.list.sort_by_key(|p| p.0 != 3);
        self.list.into_iter().map(|p| p.1).collect()
    }
}

/// 這段內容是哪一種圖片。只回傳固定的幾個字，畫面會直接用。
pub fn kind(d: &[u8]) -> Option<&'static str> {
    let brand = d.get(4..12).filter(|b| b.starts_with(b"ftyp")).map(|b| &b[4..]);
    Some(match d {
        [0xff, 0xd8, 0xff, ..] => "jpeg",
        [0x89, b'P', b'N', b'G', ..] => "png",
        [b'G', b'I', b'F', b'8', ..] => "gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "webp",
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => "tiff",
        [0xff, 0x0a, ..] | [0, 0, 0, 12, b'J', b'X', b'L', b' ', ..] => "jxl",
        [0, 0, 0, 12, b'j', b'P', ..] => "jp2",
        _ if matches!(brand, Some(b"avif" | b"avis")) => "avif",
        _ if matches!(brand, Some(b"heic" | b"heix" | b"mif1" | b"msf1")) => "heic",
        [b'B', b'M', ..] => "bmp",
        _ => return None,
    })
}

/// 有些軟體在圖片前面多寫了幾個位元組，或說明文字的結尾寫錯；從圖片真正的開頭算起。
pub fn trim(d: &[u8]) -> &[u8] {
    if kind(d).is_some() {
        return d;
    }
    // 只有兩個字母的 BMP 容易認錯，不往後找
    let at = (1..d.len().min(1024)).find(|i| matches!(kind(&d[*i..]), Some("jpeg" | "png" | "gif" | "webp")));
    at.map_or(d, |i| &d[i..])
}

pub fn find(path: &Path) -> R<Pics> {
    let mut src = Src::open(path).map_err(unread)?;
    let mut out = Pics::default();
    loose::whole(&mut src, &mut out)?;
    Ok(out)
}

impl loose::Want for Pics {
    fn id3(&mut self, src: &mut Src, at: u64) -> R<Option<u64>> {
        id3::pictures(src, at, self)
    }
    fn flac(&mut self, src: &mut Src, at: u64) -> R<()> {
        vorbis::flac_pictures(src, at, self)
    }
    fn ogg(&mut self, src: &mut Src) -> R<()> {
        vorbis::ogg_pictures(src, self)
    }
    fn mp4(&mut self, src: &mut Src, at: u64) -> R<()> {
        mp4::pictures(src, at, self)
    }
    fn ape(&mut self, src: &mut Src) -> R<()> {
        other::pictures(src, self)
    }
    fn asf(&mut self, src: &mut Src, at: u64) -> R<()> {
        asf::pictures(src, at, self)
    }
    fn mkv(&mut self, src: &mut Src, at: u64) -> R<()> {
        mkv::pictures(src, at, self)
    }
    fn torn(&mut self) {
        self.torn = true;
    }
}

/// 最後的辦法：標籤的外殼完全看不懂時，直接在檔案開頭與結尾找一張完整的圖。
/// 只認得出頭尾的 JPEG 與 PNG，聲音裡碰巧出現的幾個位元組不會被當成圖。
pub fn rough(path: &Path) -> R<Option<Vec<u8>>> {
    let mut src = Src::open(path).map_err(unread)?;
    let last = src.len.saturating_sub(4 << 20).max(1 << 20);
    for (from, n) in [(0, (1 << 20) + 16), (last, 4 << 20)] {
        let area = src.at(from, n)?;
        let mut tries = 0;
        for i in (0..area.len().saturating_sub(12)).filter(|i| start(&area[*i..])) {
            tries += 1;
            if tries > TRIES {
                break;
            }
            let at = from + i as u64;
            let d = src.at(at, 16 << 20)?;
            if let Some(end) = end(&d) {
                return Ok(Some(d[..end].to_vec()));
            }
        }
    }
    Ok(None)
}

const TRIES: usize = 8;

fn start(d: &[u8]) -> bool {
    match d[0] {
        0x89 => d.starts_with(b"\x89PNG\r\n\x1a\n"),
        0xff => d.starts_with(b"\xff\xd8\xff") && (matches!(d.get(6..10), Some(b"JFIF" | b"Exif" | b"Adob" | b"ICC_")) || d.starts_with(b"\xff\xd8\xff\xdb\0")),
        _ => false,
    }
}

/// 這張圖到哪裡結束；中間斷掉或接不起來時是 None。
fn end(d: &[u8]) -> Option<usize> {
    if d[0] == 0x89 {
        let mut at = 8usize;
        loop {
            let n = be32(d, at).ok()? as usize;
            let name = d.get(at + 4..at + 8)?;
            at = at.checked_add(n)?.checked_add(12).filter(|x| *x <= d.len() && name.is_ascii())?;
            if name == b"IEND" {
                return Some(at);
            }
        }
    }
    let mut at = 2usize;
    loop {
        // 標記前面可以補好幾個 0xff
        while d.get(at)? == &0xff && d.get(at + 1)? == &0xff {
            at += 1;
        }
        let [0xff, m] = *d.get(at..at + 2)? else { return None };
        at += 2;
        match m {
            0xd9 => return Some(at),
            0xd0..=0xd7 | 1 => {}
            _ => {
                at += be16(d, at).ok().filter(|n| *n >= 2)? as usize;
                if m == 0xda {
                    // 影像內容：一直到下一個真正的標記
                    at += d.get(at..)?.windows(2).position(|w| w[0] == 0xff && !matches!(w[1], 0 | 0xd0..=0xd7 | 0xff))?;
                }
            }
        }
    }
}

/// 內容完整、只是檢查碼不對或少了結尾的 PNG：重新接好。別的壞法是 None。
pub fn mend(d: &[u8]) -> Option<Vec<u8>> {
    let mut out = d.get(..8).filter(|h| kind(h) == Some("png"))?.to_vec();
    let mut at = 8usize;
    while let Ok(n) = be32(d, at) {
        let Some(body) = d.get(at + 4..at.checked_add(8)?.checked_add(n as usize)?) else { break };
        let mut crc = flate2::Crc::new();
        crc.update(body);
        [&n.to_be_bytes()[..], body, &crc.sum().to_be_bytes()].iter().for_each(|x| out.extend_from_slice(x));
        at += body.len() + 8;
        if body.starts_with(b"IEND") {
            return Some(out);
        }
    }
    out.extend_from_slice(b"\0\0\0\0IEND\xae\x42\x60\x82");
    Some(out)
}
