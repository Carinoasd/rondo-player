//! SACD 的目錄（Scarlet Book）：專輯、每一首的名稱與起訖。
//!
//! 開頭 510 個磁區是一般光碟的檔案系統，第 510 磁區起是總目錄（520、530 各有一份備份），裡面寫著雙聲道區與多聲道區的目錄在哪裡。
//! 內容不可信：每個位移都先確認在範圍內，讀多少有上限。
use encoding_rs::{Encoding, BIG5, EUC_KR, GBK, SHIFT_JIS, WINDOWS_1252};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// 一個磁區裡的內容。
pub const SECTOR: usize = 2048;
/// 一秒幾格，和 CUE 的時間單位相同。
pub const RATE: i64 = 75;
const MASTER: [u64; 3] = [510, 520, 530];
/// 一個區域的目錄最多幾個磁區；規格是 96。
const TOP: u64 = 128;
const TRACKS: usize = 255;

/// 為什麼不能用。
#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    /// 檔案現在讀不到，之後可以再試
    Read(String),
    /// 不是 SACD：一般的資料光碟、DVD
    Other,
    /// 是 SACD，但是播不了；內容可以直接給使用者看
    Bad(&'static str),
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        // 檔案比目錄寫的短
        if e.kind() == io::ErrorKind::UnexpectedEof { Self::Bad("SACD 的內容不完整") } else { Self::Read(e.to_string()) }
    }
}

pub type Result<T> = std::result::Result<T, Stop>;

/// ISO 檔。有的工具把每個磁區前後的 16 個位元組也存進來。
pub struct Image {
    file: File,
    /// 磁區之間的距離，以及內容從哪裡開始
    step: (u64, u64),
    pub sectors: u64,
}

impl Image {
    /// 不是 SACD 的很快就知道：只讀三個地方。
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        for step in [(2048, 0), (2064, 12)] {
            for at in MASTER {
                let mut id = [0; 8];
                let from = at * step.0 + step.1;
                if from + SECTOR as u64 > len {
                    continue;
                }
                file.seek(SeekFrom::Start(from))?;
                file.read_exact(&mut id)?;
                if &id == b"SACDMTOC" {
                    return Ok(Self { file, step, sectors: (len - step.1).div_ceil(step.0) });
                }
            }
        }
        Err(Stop::Other)
    }

    /// 從第 `at` 個磁區起讀 `n` 個；超過檔尾的部分不給。
    pub fn read(&mut self, at: u64, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        out.clear();
        let n = n.min(self.sectors.saturating_sub(at) as usize);
        if n == 0 {
            return Ok(());
        }
        let (step, skip) = self.step;
        self.file.seek(SeekFrom::Start(at * step))?;
        let want = step * n as u64;
        // 一次讀完，網路資料夾才不會多等好幾個來回
        out.resize(want as usize, 0);
        let mut have = 0;
        while have < out.len() {
            match self.file.read(&mut out[have..]) {
                Ok(0) => break,
                Ok(k) => have += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if step != SECTOR as u64 {
            let whole = have.saturating_sub(skip as usize).div_ceil(step as usize);
            for i in 0..whole {
                let from = i * step as usize + skip as usize;
                let to = (from + SECTOR).min(out.len());
                out.copy_within(from..to, i * SECTOR);
            }
            have = if (have as u64) < want { (have / step as usize) * SECTOR } else { whole * SECTOR };
        }
        out.truncate(have / SECTOR * SECTOR);
        Ok(())
    }

    fn need(&mut self, at: u64, n: usize) -> Result<Vec<u8>> {
        let mut b = Vec::new();
        self.read(at, n, &mut b)?;
        if b.len() == n * SECTOR { Ok(b) } else { Err(Stop::Bad("SACD 的內容不完整")) }
    }
}

fn be16(b: &[u8], i: usize) -> u64 {
    b.get(i..i + 2).map_or(0, |x| u64::from(u16::from_be_bytes([x[0], x[1]])))
}

fn be32(b: &[u8], i: usize) -> u64 {
    b.get(i..i + 4).map_or(0, |x| u64::from(u32::from_be_bytes([x[0], x[1], x[2], x[3]])))
}

// ---------- 文字 ----------

fn charset(code: u8) -> &'static Encoding {
    match code & 7 {
        3 => SHIFT_JIS,
        4 => EUC_KR,
        5 => GBK,
        6 => BIG5,
        _ => WINDOWS_1252,
    }
}

/// 以 0 結尾的一段文字。
fn raw(b: &[u8], at: usize) -> &[u8] {
    let b = b.get(at..).unwrap_or_default();
    let b = &b[..b.len().min(1000)];
    &b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]
}

fn text(e: &'static Encoding, b: &[u8]) -> String {
    let t = e.decode_without_bom_handling(b).0;
    // 實際的光碟偶爾混進控制字元
    let t: String = t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    t.trim_matches(|c: char| c.is_whitespace() || c == '\u{fffd}').to_string()
}

/// 固定長度、後面補空白的英數字，例如目錄編號。
fn code(b: &[u8]) -> String {
    b.iter().take_while(|c| **c != 0).filter(|c| c.is_ascii_graphic() || **c == b' ').map(|c| *c as char).collect::<String>().trim().to_string()
}

const GENRES: [&str; 30] = ["", "", "Adult Contemporary", "Alternative Rock", "Children's Music", "Classical", "Contemporary Christian", "Country", "Dance", "Easy Listening",
    "Erotic", "Folk", "Gospel", "Hip-Hop", "Jazz", "Latin", "Musical", "New Age", "Opera", "Operetta", "Pop", "Rap", "Reggae", "Rock", "Rhythm & Blues", "Sound Effects",
    "Soundtrack", "Spoken Word", "World", "Blues"];

/// 一格四個位元組：分類、保留、類型。
fn genre(b: &[u8]) -> String {
    b.as_chunks::<4>().0.iter().filter(|g| g[0] == 1).filter_map(|g| GENRES.get(usize::from(g[3]))).find(|g| !g.is_empty()).map_or(String::new(), |g| g.to_string())
}

// ---------- 目錄 ----------

/// 沒有寫的是空的。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub writer: String,
    pub composer: String,
    pub arranger: String,
    pub genre: String,
    pub isrc: String,
    /// 從區域開頭算起的格數
    pub start: i64,
    pub len: i64,
    /// 從哪個磁區開始；0 是沒有寫
    pub sector: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Toc {
    pub album: String,
    pub artist: String,
    pub label: String,
    pub catalog: String,
    pub genre: String,
    pub year: Option<i64>,
    /// 套裝裡的第幾片；只有一片的沒有
    pub disc: Option<i64>,
    pub tracks: Vec<Track>,
    /// 聲音在哪些磁區，頭尾都包含
    pub first: u64,
    pub last: u64,
    /// 用 DST 壓縮
    pub dst: bool,
}

const BROKEN: &str = "SACD 的目錄壞了";

/// 讀雙聲道區。只有多聲道的說明原因。
pub fn read(image: &mut Image) -> Result<Toc> {
    let (mut all, mut lost): (Option<Result<Toc>>, _) = (None, None);
    for at in MASTER {
        let m = match image.need(at, 10) {
            Ok(m) => m,
            // 只有這一份讀不到的，看備份；全部讀不到就不能下結論
            Err(e @ Stop::Read(_)) => {
                lost = Some(e);
                continue;
            }
            Err(_) => continue,
        };
        if !m.starts_with(b"SACDMTOC") {
            continue;
        }
        match disc(image, &m) {
            Ok(t) => return Ok(t),
            Err(Stop::Read(e)) => return Err(Stop::Read(e)),
            // 前面說的原因通常比較準
            e => { all.get_or_insert(e); }
        }
    }
    match lost {
        Some(e) => Err(e),
        None => all.unwrap_or(Err(Stop::Bad(BROKEN))),
    }
}

fn disc(image: &mut Image, m: &[u8]) -> Result<Toc> {
    let mut t = Toc { year: Some(be16(m, 120) as i64).filter(|y| (1900..2200).contains(y)), ..Toc::default() };
    let (set, no) = (be16(m, 16) as i64, be16(m, 18) as i64);
    t.disc = (set > 1 && (1..=set).contains(&no)).then_some(no);
    t.catalog = [88, 24].map(|i| code(&m[i..i + 16])).into_iter().find(|c| !c.is_empty()).unwrap_or_default();
    t.genre = [104, 40].map(|i| genre(&m[i..i + 16])).into_iter().find(|g| !g.is_empty()).unwrap_or_default();
    let count = usize::from(m[128]).clamp(1, 8);
    for n in 0..count {
        let (Some(b), e) = (m.get((n + 1) * SECTOR..(n + 2) * SECTOR).filter(|b| b.starts_with(b"SACDText")), charset(m[136 + n * 4 + 2])) else { continue };
        // 前八個是專輯，後八個是這一片；沒有寫的位置是 0
        let get = |i: usize| Some(be16(b, 16 + i * 2) as usize).filter(|p| *p >= 48).map(|p| text(e, raw(b, p))).unwrap_or_default();
        for (to, places) in [(&mut t.album, [0, 8]), (&mut t.artist, [1, 9]), (&mut t.label, [2, 10])] {
            if to.is_empty() {
                *to = places.into_iter().map(get).find(|s| !s.is_empty()).unwrap_or_default();
            }
        }
    }
    let areas = [(64, 84), (68, 84), (72, 86), (76, 86)].map(|(a, n)| (be32(m, a), be16(m, n).clamp(1, TOP)));
    let mut why = if areas.iter().all(|a| a.0 == 0) { BROKEN } else { "SACD 沒有雙聲道的內容" };
    for (at, n) in areas.into_iter().filter(|a| a.0 > 0) {
        let mut b = Vec::new();
        image.read(at, n as usize, &mut b)?;
        if b.starts_with(b"MULCHTOC") {
            continue;
        }
        if !b.starts_with(b"TWOCHTOC") {
            why = BROKEN;
            continue;
        }
        match area(&b, &mut t, image.sectors) {
            Ok(()) => return Ok(t),
            Err(e) => why = e,
        }
    }
    Err(Stop::Bad(why))
}

fn area(b: &[u8], t: &mut Toc, end: u64) -> std::result::Result<(), &'static str> {
    if b[20] != 4 {
        return Err("不支援這種 SACD 的取樣率");
    }
    if b[32] != 2 {
        return Err("SACD 沒有雙聲道的內容");
    }
    t.dst = b[21] & 15 == 0;
    (t.first, t.last) = (be32(b, 72), be32(b, 76));
    let count = usize::from(b[69]);
    if count == 0 || t.first < 510 || t.last < t.first {
        return Err(BROKEN);
    }
    if t.first >= end {
        return Err("SACD 的內容不完整");
    }
    // 每一段開頭都有名稱；不照順序、中間多了別的也找得到
    let find = |id: &[u8]| (1..b.len() / SECTOR).map(|i| &b[i * SECTOR..]).filter(|s| s.starts_with(id)).collect::<Vec<_>>();
    let times = *find(b"SACDTRL2").first().ok_or(BROKEN)?;
    let time = |i: usize| {
        let [m, s, f] = [0, 1, 2].map(|k| i64::from(*times.get(i + k).unwrap_or(&0)));
        (s < 60 && f < RATE).then_some((m * 60 + s) * RATE + f)
    };
    let places = find(b"SACDTRL1").first().copied();
    let mut tracks = Vec::new();
    for i in 0..count.min(TRACKS) {
        let (start, len) = (time(8 + i * 4).ok_or(BROKEN)?, time(8 + TRACKS * 4 + i * 4).ok_or(BROKEN)?);
        let sector = places.map_or(0, |p| be32(p, 8 + i * 4));
        tracks.push(Track { start, len, sector, ..Track::default() });
    }
    if tracks.windows(2).any(|w| w[1].start <= w[0].start) {
        return Err(BROKEN);
    }
    if let Some(g) = find(b"SACD_IGL").first() {
        for (i, x) in tracks.iter_mut().enumerate() {
            let c = g.get(8 + i * 12..20 + i * 12).unwrap_or_default();
            if c.len() == 12 && c.iter().all(u8::is_ascii_alphanumeric) {
                x.isrc = code(c);
            }
            let at = 8 + TRACKS * 12 + 4 + i * 4;
            x.genre = genre(g.get(at..at + 4).unwrap_or_default());
        }
    }
    // 一種語言一段；第一種是這張光碟主要的，沒有寫的才用後面的補
    for (n, s) in find(b"SACDTTxt").into_iter().enumerate().take(10) {
        let e = charset(b[88 + n * 4 + 2]);
        for (i, x) in tracks.iter_mut().enumerate() {
            let at = be16(s, 8 + i * 2) as usize;
            if at >= 8 + count * 2 {
                names(s, at, e, x);
            }
        }
    }
    t.tracks = tracks;
    Ok(())
}

/// 一首的文字：幾項，接著每項是種類、保留、以 0 結尾的文字，補 0 到四的倍數。
fn names(s: &[u8], at: usize, e: &'static Encoding, x: &mut Track) {
    let n = usize::from(*s.get(at).unwrap_or(&0)).min(14);
    let mut p = at + 4;
    for i in 0..n {
        let Some(kind) = s.get(p) else { return };
        let b = raw(s, p + 2);
        let to = match kind {
            1 => &mut x.title,
            2 => &mut x.artist,
            3 => &mut x.writer,
            4 => &mut x.composer,
            5 => &mut x.arranger,
            _ => &mut String::new(),
        };
        if to.is_empty() {
            *to = text(e, b);
        }
        p += 2 + b.len();
        if i + 1 < n {
            // 補了幾個 0 各家不同；空白的項目也算一項
            p += s.get(p..).unwrap_or_default().iter().take(8).take_while(|c| **c == 0).count().max(1);
        }
    }
}
