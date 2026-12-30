//! 使用 APEv2 標籤的格式：Monkey's Audio、WavPack。
use super::reader::*;
use super::pics::Pics;
use super::{vorbis, Parsed, Raw};
use crate::charset;
use std::collections::HashMap;

/// APEv2 標籤的內容與項目數；可能在檔尾、ID3v1 之前或檔頭。
fn block(src: &mut Src) -> R<Option<(u64, u64, u32)>> {
    const MAGIC: &[u8] = b"APETAGEX";
    let len = src.len;
    let mut foot = None;
    if len >= 32 && src.at(len - 32, 8)? == MAGIC {
        foot = Some(len - 32);
    } else if len >= 160 && src.at(len - 128, 3)? == b"TAG" && src.at(len - 160, 8)? == MAGIC {
        foot = Some(len - 160);
    }
    let (start, size, count) = if let Some(f) = foot {
        let h = src.exact(f, 32)?;
        let size = le32(&h, 12)? as u64;
        let start = (f + 32).checked_sub(size).ok_or("APE 標籤不正確")?;
        (start, size.checked_sub(32).ok_or("APE 標籤不正確")?, le32(&h, 16)?)
    } else if src.at(0, 8)? == MAGIC {
        let h = src.exact(0, 32)?;
        let size = le32(&h, 12)? as u64;
        let has_foot = size >= 32 && src.at(size, 8)? == MAGIC;
        (32, if has_foot { size - 32 } else { size }, le32(&h, 16)?)
    } else {
        return Ok(None);
    };
    Ok(Some((start, size, count)))
}

/// 圖片項目：檔名、一個零、圖片內容。
pub fn pictures(src: &mut Src, out: &mut Pics) -> R<()> {
    let Some((mut at, size, count)) = block(src)? else { return Ok(()) };
    let end = at.saturating_add(size).min(src.len);
    for _ in 0..count.min(1000) {
        if at + 8 >= end {
            break;
        }
        let h = src.at(at, 8 + 256)?;
        let n = le32(&h, 0)? as u64;
        let len = h[8..].iter().position(|b| *b == 0).ok_or("APE 標籤不正確")?;
        let key = String::from_utf8_lossy(&h[8..8 + len]).to_ascii_lowercase();
        at += 9 + len as u64;
        if n > end.saturating_sub(at) {
            return fail("APE 標籤不完整");
        }
        if key.starts_with("cover art") && out.fits(n) {
            let v = src.at(at, n)?;
            let skip = if super::pics::kind(&v).is_some() { 0 } else { v.iter().position(|b| *b == 0).map_or(0, |i| i + 1) };
            let kind = if key.contains("front") { 3 } else if key.contains("back") { 4 } else { 0 };
            out.add(kind, v[skip..].to_vec());
        }
        at += n;
    }
    Ok(())
}

/// 比 `apev2` 寬鬆：一項寫壞時，其他的照樣讀。
pub fn texts(src: &mut Src) -> R<Raw> {
    let Some((mut at, size, count)) = block(src)? else { return Ok(Raw::new()) };
    let (end, mut low, mut left) = (at.saturating_add(size).min(src.len), HashMap::new(), 4u64 << 20);
    // 第一版（1000）沒有規定編碼，早期的軟體寫的是系統的編碼。原本的格式照舊不收，只有後來加的才猜
    let loose = src.new && matches!(le32(&src.at(end, 12)?, 8), Ok(1000));
    let mut odd: Vec<(String, Vec<u8>)> = Vec::new();
    for _ in 0..count.min(1000) {
        let h = src.at(at, 8 + 256)?;
        let Some(len) = h.get(8..).and_then(|k| k.iter().position(|b| *b == 0)) else { break };
        let (n, kind) = (le32(&h, 0)? as u64, le32(&h, 4)? >> 1 & 3);
        at += 9 + len as u64;
        if n > end.saturating_sub(at) {
            break;
        }
        if kind == 0 && n <= left {
            left -= n;
            match (std::str::from_utf8(&h[8..8 + len]), String::from_utf8(src.at(at, n)?)) {
                (Ok(k), Ok(v)) => { low.entry(k.to_ascii_lowercase()).or_insert_with(|| v.split('\0').map(str::to_string).collect()); }
                (Ok(k), Err(v)) if loose => odd.push((k.to_ascii_lowercase(), v.into_bytes())),
                _ => {}
            }
        }
        at += n;
    }
    if !odd.is_empty() {
        let e = charset::fields(&odd.iter().map(|x| x.1.clone()).collect::<Vec<_>>(), None);
        for (k, v) in odd {
            low.entry(k).or_insert_with(|| vec![charset::text(e, &v)]);
        }
    }
    Ok(vorbis::pick(low))
}

fn apev2(src: &mut Src) -> R<Option<Raw>> {
    let Some((start, size, count)) = block(src)? else { return Ok(None) };
    let tag = src.at(start, size)?;
    if tag.is_empty() {
        return Ok(None);
    }
    let (mut pos, mut low) = (0usize, HashMap::new());
    for _ in 0..count {
        if pos >= tag.len() {
            break;
        }
        let (n, flags) = (le32(&tag, pos)? as usize, le32(&tag, pos + 4)?);
        pos += 8;
        let end = tag[pos..].iter().position(|b| *b == 0).ok_or("APE 標籤不正確")?;
        let key = std::str::from_utf8(&tag[pos..pos + end]).map_err(|e| if src.old { e.to_string() } else { "APE 標籤不正確".into() })?;
        if !(2..=255).contains(&key.len()) || !key.bytes().all(|b| (b' '..=b'~').contains(&b)) || ["OggS", "TAG", "ID3", "MP+"].contains(&key) {
            return fail("APE 標籤不正確");
        }
        let key = key.to_ascii_lowercase();
        pos += end + 1;
        let value = tag.get(pos..pos.saturating_add(n)).ok_or("APE 標籤不完整")?;
        pos += n;
        match flags >> 1 & 3 {
            1 => {}
            3 => return fail("APE 標籤不正確"),
            // 規格是 UTF-8；寫壞的那一項不要，不影響其他的，也不影響長度
            _ => match std::str::from_utf8(value) {
                // 好幾個值用 `\0` 隔開；0.8.0 以前沒有拆
                Ok(s) => { low.insert(key, if src.old { vec![s.to_string()] } else { s.split('\0').map(str::to_string).collect() }); }
                Err(e) if src.old => return fail(&e.to_string()),
                Err(_) => {}
            },
        }
    }
    Ok(Some(vorbis::pick(low)))
}

/// 只認得標籤、認不出聲音格式的檔案。
pub fn tag_only(src: &mut Src) -> R<Option<Parsed>> {
    let raw = apev2(src)?;
    Ok(raw.map(|raw| Parsed { raw, ..Default::default() }))
}

pub fn ape(src: &mut Src) -> R<Parsed> {
    let h = src.exact(0, 76)?;
    if !h.starts_with(b"MAC ") {
        return fail("不是 Monkey's Audio");
    }
    let version = le16(&h, 4)?;
    let (per, last, frames, bits, rate);
    if version >= 3980 {
        (per, last, frames) = (le32(&h, 56)?, le32(&h, 60)?, le32(&h, 64)?);
        (bits, rate) = (le16(&h, 68)?, le32(&h, 72)?);
    } else {
        rate = le32(&h, 12)?;
        (frames, last) = (le32(&h, 24)?, le32(&h, 28)?);
        per = if version >= 3950 { 73728 * 4 } else if version >= 3900 || (version >= 3800 && le16(&h, 6)? == 4) { 73728 } else { 9216 };
        bits = if h[48..].starts_with(b"WAVEfmt") { le16(&h, 74)? } else { 0 };
    }
    let blocks = if frames > 0 { (frames as u64 - 1) * per as u64 + last as u64 } else { 0 };
    let dur = if rate > 0 { blocks as f64 / rate as f64 } else { 0.0 };
    Ok(Parsed { raw: apev2(src)?.unwrap_or_default(), dur, rate: rate as i64, bits: bits as i64, ..Default::default() })
}

pub fn wavpack(src: &mut Src) -> R<Parsed> {
    const RATES: [i64; 15] = [6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 192000];
    let mut h = src.exact(0, 32)?;
    let flags = le32(&h, 24)?;
    let mut rate = *RATES.get((flags >> 23 & 15) as usize).ok_or("取樣率不正確")?;
    let mut bits = ((flags & 3) + 1) as i64 * 8;
    if flags >> 31 == 1 {
        (rate, bits) = (rate * 4, 1);
    }
    let total = le32(&h, 12)?;
    let mut samples = total as u64;
    if total == u32::MAX || le32(&h, 16)? != 0 {
        let mut at = 0u64;
        samples = 0;
        while h.len() == 32 && h.starts_with(b"wvpk") {
            samples += le32(&h, 20)? as u64;
            at += le32(&h, 4)? as u64 + 8;
            h = src.at(at, 32)?;
        }
    }
    Ok(Parsed { raw: apev2(src)?.unwrap_or_default(), dur: samples as f64 / rate as f64, rate, bits, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    /// APE、WavPack 的好幾個值用 `\0` 隔開：和重複寫好幾次的 FLAC 讀到的相同；照以前的方法讀（認出搬走的檔案）時還是連在一起。
    #[test]
    fn many_values() {
        let tmp = tempfile::tempdir().unwrap();
        let list = [("Title", "歌名\0別名"), ("Artist", "東山奈央\0小倉唯"), ("Album", "專輯"), ("Album Artist", "\0東山奈央\0\0 \0小倉唯\0"), ("Composer", "Koh"), ("Lyricist", "畑亜貴\0Koh"), ("Genre", "Anime\0J-Pop"), ("Year", "2007"), ("Lyrics", "第一段\0第二段")];
        let ape: Vec<u8> = list.iter().flat_map(|(k, v)| [&(v.len() as u32).to_le_bytes()[..], &[0; 4], k.as_bytes(), &[0], v.as_bytes()].concat()).collect();
        let ape = [&ape[..], b"APETAGEX", &2000u32.to_le_bytes(), &(ape.len() as u32 + 32).to_le_bytes(), &(list.len() as u32).to_le_bytes(), &[0; 12]].concat();
        let line = |k: &str, v: &str| { let s = format!("{k}={v}"); [&(s.len() as u32).to_le_bytes()[..], s.as_bytes()].concat() };
        let lines: Vec<Vec<u8>> = list.iter().flat_map(|(k, v)| v.split('\0').map(move |v| line(k, v))).collect();
        let note = [&[0; 4][..], &(lines.len() as u32).to_le_bytes(), &lines.concat()].concat();
        let mut info = [0u8; 34];
        info[10..13].copy_from_slice(&[0x0a, 0xc4, 0x42]);
        let same = |name: &str, body: Vec<u8>| {
            let p = tmp.path().join(name);
            std::fs::write(&p, body).unwrap();
            let shown = |mut t: serde_json::Value| { ["ok", "dur", "rate", "bits"].iter().for_each(|k| drop(t.as_object_mut().unwrap().remove(*k))); t };
            (shown(crate::tags::read(&p)), shown(crate::tags::plain(&p, false)), crate::tags::lyrics(&p))
        };
        let (flac, _, lyrics) = same("a.flac", [&b"fLaC\0\0\0\x22"[..], &info, &[0x84], &(note.len() as u32).to_be_bytes()[1..], &note].concat());
        assert_eq!((&flac["title"], &flac["artist"], &flac["albumartist"], &flac["genre"]), (&json!("歌名"), &json!(["東山奈央", "小倉唯"]), &json!(["東山奈央", "小倉唯"]), &json!("Anime")));
        let mut wv = [0; 32];
        wv[..4].copy_from_slice(b"wvpk");
        let mut mac = [0; 76];
        mac[..6].copy_from_slice(b"MAC \x96\x0f");
        for (name, head) in [("a.wv", &wv[..]), ("a.ape", &mac)] {
            let (now, old, words) = same(name, [head, &ape].concat());
            assert_eq!((&now, &words), (&flac, &lyrics), "{name}");
            assert_eq!((&old["title"], &old["artist"], &old["albumartist"], &old["genre"]), (&json!("歌名\0別名"), &json!(["東山奈央\0小倉唯"]), &json!(["東山奈央\0\0 \0小倉唯"]), &json!("Anime\0J-Pop")), "{name}");
        }
    }
}
