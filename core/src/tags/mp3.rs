//! MP3 的長度與取樣率：有 Xing/Info/VBRI 就用它，沒有就用檔案大小估。
use super::reader::*;
use super::{id3, loose, other, Parsed};

const V1L1: [u32; 15] = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448];
const V1L2: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
const V1L3: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const V2L1: [u32; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256];
const V2L23: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

#[derive(Clone, Copy)]
struct Frame {
    at: u64,
    next: u64,
    rate: u32,
    bitrate: u32,
    /// 檔頭有寫總長度時才有
    dur: Option<f64>,
    sure: bool,
}

fn frame(src: &mut Src, at: u64) -> R<Option<Frame>> {
    let h = src.at(at, 4)?;
    if h.len() < 4 || h[0] != 0xff || h[1] & 0xe0 != 0xe0 {
        return Ok(None);
    }
    let (ver, layer) = (h[1] >> 3 & 3, 4 - (h[1] >> 1 & 3) as usize);
    let (br, sr, pad, mono) = ((h[2] >> 4) as usize, (h[2] >> 2 & 3) as usize, (h[2] >> 1 & 1) as u32, h[3] >> 6 == 3);
    if ver == 1 || layer == 4 || sr == 3 || br == 15 || br == 0 {
        return Ok(None);
    }
    let v1 = ver == 3;
    let table = match (v1, layer) {
        (true, 1) => V1L1,
        (true, 2) => V1L2,
        (true, _) => V1L3,
        (_, 1) => V2L1,
        _ => V2L23,
    };
    let bitrate = table[br] * 1000;
    let rate = [44100, 48000, 32000][sr] / match ver { 3 => 1, 2 => 2, _ => 4 };
    let (samples, slot) = match (layer, v1) {
        (1, _) => (384, 4),
        (3, false) => (576, 1),
        _ => (1152, 1),
    };
    let len = (samples / 8 * bitrate / rate + pad) * slot;
    let mut f = Frame { at, next: at + len as u64, rate, bitrate, dur: None, sure: false };
    if layer == 3 {
        let x = at + match (v1, mono) { (true, false) => 36, (false, true) => 13, _ => 21 };
        let b = src.at(x, 120 + 47)?;
        if b.len() >= 8 && (b.starts_with(b"Xing") || b.starts_with(b"Info")) {
            let flags = be32(&b, 4)?;
            let mut i = 8;
            let mut ok = true;
            let mut frames = None;
            for (bit, n) in [(1, 4), (2, 4), (4, 100), (8, 4)] {
                if flags & bit != 0 {
                    ok &= b.len() >= i + n;
                    if bit == 1 && ok {
                        frames = Some(be32(&b, i)?);
                    }
                    i += n;
                }
            }
            if ok {
                f.sure = true;
                if let Some(n) = frames {
                    let all = samples as i64 * n as i64 - trimmed(b.get(i..).unwrap_or_default());
                    f.dur = Some(all.max(0) as f64 / rate as f64);
                }
                return Ok(Some(f));
            }
        }
        let b = src.at(at + 36, 26)?;
        if b.len() == 26 && b.starts_with(b"VBRI") && be16(&b, 4)? == 1 {
            let (n, size) = (be16(&b, 18)? as u64, be16(&b, 22)? as u64);
            if matches!(size, 2 | 4) && n * size <= src.len.saturating_sub(at + 62) {
                f.sure = true;
                f.dur = Some((samples as u64 * be32(&b, 14)? as u64) as f64 / rate as f64);
            }
        }
    }
    Ok(Some(f))
}

/// LAME 標頭記錄的頭尾填充取樣數。
fn trimmed(b: &[u8]) -> i64 {
    let Some(head) = b.get(..20).filter(|h| h.starts_with(b"LAME") || h.starts_with(b"L3.99")) else { return 0 };
    let i = head.iter().position(|c| !b"EMAL".contains(c)).unwrap_or(20);
    let Some(major) = head.get(i).filter(|c| c.is_ascii_digit()).map(|c| c - b'0') else { return 0 };
    let rest = &head[i + 1..];
    let rest = &rest[rest.iter().position(|c| *c != b'.').unwrap_or(rest.len())..];
    let n = rest.iter().position(|c| !c.is_ascii_digit()).unwrap_or(rest.len());
    let minor = std::str::from_utf8(&rest[..n]).ok().and_then(|s| s.parse::<u64>().ok());
    let Some(minor) = minor else { return 0 };
    let rest = &rest[n..];
    let old = (major as u64, minor) < (3, 90) || ((major as u64, minor) == (3, 90) && rest.len() >= 11 && rest[rest.len() - 11] == b'(');
    let Some(p) = b.get(9..36).filter(|p| !old && rest.len() >= 11 && p[0] >> 4 == 0) else { return 0 };
    ((p[12] as i64) << 4 | (p[13] >> 4) as i64) + ((p[13] as i64 & 15) << 8 | p[14] as i64)
}

pub fn mp3(src: &mut Src) -> R<Parsed> {
    let tag = id3::read(src, 0)?;
    let mut at = tag.as_ref().map_or(0, |t| t.size);
    // 有些軟體會疊好幾個標籤
    loop {
        let h = src.at(at, 10)?;
        let n = if h.len() == 10 && h.starts_with(b"ID3") { id3::padded(&h[6..]) as u64 } else { 0 };
        if n == 0 {
            break;
        }
        at += 10 + n;
    }
    let f = sync(src, at)?.ok_or("找不到 MP3 聲音")?;
    let dur = f.dur.unwrap_or_else(|| 8.0 * (src.len - f.at) as f64 / f.bitrate as f64);
    let mut p = Parsed { dur, rate: f.rate as i64, ..Default::default() };
    if let Some(t) = tag {
        p.raw = t.raw();
        // ID3v1 每欄只有三十個位元組，也沒有寫編碼；旁邊有 APE 標籤時，逐欄以它為準
        if !t.tail.is_empty() && !src.old {
            let ape = match other::texts(src) {
                Err(e) if e.starts_with(UNREADABLE) => return Err(e),
                r => r.unwrap_or_default(),
            };
            // 歌名、演出者、專輯都不是 ID3v2 寫的，就整個看 APE；不然只換掉從 ID3v1 補的
            let whole = !["TIT2", "TPE1", "TALB"].iter().any(|id| t.has(id) && !t.tail.contains(id));
            let from = |k: &str| [("title", "TIT2"), ("artist", "TPE1"), ("album", "TALB"), ("date", "TDRC"), ("date", "TYER"), ("track", "TRCK"), ("genre", "TCON")].iter().any(|x| x.0 == k && t.tail.contains(&x.1));
            p.raw.extend(ape.into_iter().filter(|(k, _)| loose::SHOWN.contains(k) && (whole || from(k))));
        }
    }
    Ok(p)
}

/// 第一格聲音的取樣率與聲道數；不是 Layer III 的是 None。
pub(super) fn head(src: &mut Src, at: u64) -> R<Option<(u32, u32)>> {
    let Some(f) = sync(src, at)? else { return Ok(None) };
    let h = src.exact(f.at, 4)?;
    Ok((h[1] >> 1 & 3 == 1).then_some((f.rate, if h[3] >> 6 == 3 { 1 } else { 2 })))
}

/// 在前 1 MB 內找聲音的開頭；連續四格都正確才算數。
fn sync(src: &mut Src, start: u64) -> R<Option<Frame>> {
    let (mut backup, mut tries, mut at) = (None, 1500, start);
    let end = start.saturating_add(1 << 20).min(src.len);
    while at + 1 < end {
        let block = src.at(at, 4096.min(end - at))?;
        for i in 0..block.len().saturating_sub(1) {
            if block[i] != 0xff || block[i + 1] & 0xe0 != 0xe0 {
                continue;
            }
            tries -= 1;
            if tries <= 0 {
                return Ok(backup);
            }
            let (mut pos, mut got) = (at + i as u64, Vec::new());
            while got.len() < 4 {
                let Some(f) = frame(src, pos)? else { break };
                pos = f.next;
                got.push(f);
                if f.sure {
                    return Ok(Some(f));
                }
            }
            match got.len() {
                4 => return Ok(Some(got[0])),
                2.. if backup.is_none() => backup = Some(got[0]),
                _ => {}
            }
        }
        at += block.len().saturating_sub(1).max(1) as u64;
    }
    Ok(backup)
}
