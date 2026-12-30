//! TAK（Tom's lossless Audio Kompressor）。檔頭是一塊一塊的，標籤是檔尾的 APEv2。
//! 格式照作者的 `takStream.pas`；解得開哪幾種照 FFmpeg 的 `takdec.c`。
use super::reader::*;
use super::{id3, other, Codec, Parsed, Raw, Sound};

/// 正常的檔案不到十塊。
const MAX_BLOCKS: usize = 64;

pub fn is(_src: &mut Src, _at: u64, h: &[u8]) -> R<bool> {
    Ok(h.starts_with(b"tBaK"))
}

struct Head {
    /// 壓縮的方法：0 是 TAK 1.x，2 是 2.0 以後，4 是 2.2 以後的多聲道
    codec: u32,
    /// 0 是整數；其他的保留給以後用
    kind: u32,
    rate: u32,
    bits: u32,
    channels: u32,
    n: u64,
    /// 檢查碼對，而且聲音沒有少一截；`all` 才會看
    whole: bool,
    /// STREAMINFO 的內容，連同檢查碼
    body: Vec<u8>,
    /// 檢查碼對
    good: bool,
    /// 聲音從哪裡開始、到哪裡結束；結尾不一定有寫。`all` 才會看
    first: u64,
    last: Option<u64>,
}

/// 種類一個位元組、長度三個，接著是內容；最後三個位元組多半是檢查碼。第一塊照規定是 STREAMINFO。
fn head(src: &mut Src, at: u64, all: bool) -> R<Head> {
    let (mut at, mut info, mut last) = (at + 4, None, None);
    for _ in 0..MAX_BLOCKS {
        let h = le32(&src.exact(at, 4)?, 0)?;
        let (kind, size) = (h & 0x7f, u64::from(h >> 8));
        at += 4;
        if size > src.len.saturating_sub(at) {
            return fail("TAK 檔頭不完整");
        }
        match kind {
            0 => break,
            1 if info.is_none() => info = Some(src.exact(at, size.min(64))?),
            7 if all && size == 11 => last = Some(le64(&src.exact(at, 11)?, 0)?),
            _ => {}
        }
        at += size;
        if info.is_some() && !all {
            break;
        }
    }
    let b = info.ok_or("沒有 STREAMINFO")?;
    // 由低位元往高位元排，合計 80 個位元
    let x = u128::from(le64(&b, 0)?) | u128::from(le16(&b, 8)?) << 64;
    let get = |from: u32, n: u32| (x >> from) as u64 & ((1 << n) - 1);
    // 最後一格的位置從檔頭的結尾算起
    let last = last.map(|l| at + (l & 0xff_ffff_ffff) + (l >> 40));
    let cut = last.is_some_and(|l| l > src.len);
    let body = b.len().saturating_sub(3);
    let sum = b[body..].iter().rev().fold(0, |n, x| n << 8 | u32::from(*x));
    let good = crc24(&b[..body]) == sum;
    Ok(Head {
        codec: get(0, 6) as u32, n: get(14, 35), kind: get(49, 3) as u32, rate: get(52, 18) as u32 + 6000,
        bits: get(70, 5) as u32 + 8, channels: get(75, 4) as u32 + 1, whole: !cut && good, body: b, good, first: at, last: last.filter(|_| !cut),
    })
}

/// RFC 2440 的檢查碼。
fn crc24(b: &[u8]) -> u32 {
    b.iter().fold(0xb7_04ce, |c, x| (0..8).fold(c ^ u32::from(*x) << 16, |c, _| (c << 1 ^ if c & 0x80_0000 != 0 { 0x86_4cfb } else { 0 }) & 0xff_ffff))
}

pub(super) const OLD: &str = "這個 TAK 是舊版（1.x）的，用新版 TAK 重新壓縮後才能播";
pub(super) const RARE: &str = "這個 TAK 的壓縮方法太少見，解不開";

fn reason(h: &Head) -> Option<&'static str> {
    match h.codec {
        // 1 是 2.0 測試版用的，正式版沒有
        0 | 1 => Some(OLD),
        2 | 4 if h.kind == 0 && matches!(h.bits, 8 | 16 | 24) && h.channels <= if h.codec == 2 { 2 } else { 6 } => None,
        _ => Some(RARE),
    }
}

pub fn read(src: &mut Src, at: u64) -> R<Parsed> {
    let h = head(src, at, false)?;
    // 作者的工具只寫 APE，別的標籤多半是後來誤加的
    let raw = tags(src, true)?;
    Ok(Parsed { raw, dur: h.n as f64 / f64::from(h.rate), rate: h.rate.into(), bits: h.bits.into(), err: reason(&h).map(Into::into) })
}

pub fn sound(src: &mut Src, at: u64) -> R<Sound> {
    let h = head(src, at, true)?;
    Ok(Sound { codec: Codec::Tak, rate: h.rate, bits: h.bits, channels: h.channels, frames: (h.whole && h.n > 0).then_some(h.n), ..Default::default() })
}

pub fn locked(src: &mut Src, at: u64) -> R<Option<&'static str>> {
    Ok(reason(&head(src, at, false)?))
}

// ---------- 從中間開始 ----------

/// 一格的開頭。
struct Frame {
    /// 在讀到的這一塊的哪裡
    at: usize,
    num: u64,
    /// 帶著 STREAMINFO 的，解碼要從這種開始；最前面的十個位元組
    info: Option<[u8; 10]>,
}

/// 開頭最長的時候。
const LONGEST: usize = 40;

/// 同步字、旗標、編號、最後一格的取樣數、STREAMINFO、檢查碼。同步字碰巧出現很常見，檢查碼對才算。
fn frame(b: &[u8], at: usize) -> Option<Frame> {
    let b = b.get(at..)?;
    let b = &b[..b.len().min(LONGEST)];
    if !b.starts_with(&[0xff, 0xa0]) || b.len() < 8 {
        return None;
    }
    let get = |from: usize, n: usize| (0..n).try_fold(0u32, |v, i| Some(v | u32::from(b.get((from + i) / 8)? >> ((from + i) % 8) & 1) << i));
    let (flags, num) = (get(16, 3)?, get(19, 21)?);
    let mut pos = if flags & 1 != 0 { 56 } else { 40 };
    let mut info = None;
    if flags & 2 != 0 {
        info = Some(b.get(pos / 8..pos / 8 + 10)?.try_into().ok()?);
        let (channels, more) = (get(pos + 75, 4)? as usize + 1, get(pos + 79, 1)? != 0);
        pos += 80;
        if more {
            let layout = get(pos + 5, 1)? != 0;
            pos += 6 + if layout { channels * 6 } else { 0 };
        }
        pos += if get(pos, 6)? != 0 { 31 } else { 6 };
    }
    let n = pos.div_ceil(8);
    let sum = le32(b, n - 1).ok().filter(|_| flags & 4 == 0)? >> 8;
    (crc24(&b[..n]) == sum).then_some(Frame { at, num: num.into(), info })
}

/// 這一塊裡的每一格，編號要一路變大、都在 `from` 與 `to` 之間。
fn frames(b: &[u8], from: u64, to: u64) -> Vec<Frame> {
    let mut all: Vec<Frame> = Vec::new();
    for i in 0..b.len().saturating_sub(1) {
        if b[i] == 0xff && b[i + 1] == 0xa0 {
            if let Some(f) = frame(b, i).filter(|f| f.num >= all.last().map_or(from, |l| l.num + 1) && f.num <= to) {
                all.push(f);
            }
        }
    }
    all
}

/// 前面換成替身的一首歌：先接 `head`，再接原檔的 `from` 到 `end`。
#[derive(Debug)]
pub struct Skip {
    /// 檔頭、最前面兩格，以及中間每一格的開頭；播放核心只數有幾格，時間就和原檔一樣
    pub head: Vec<u8>,
    pub from: u64,
    /// 檔頭有寫才知道
    pub end: Option<u64>,
    /// 從第幾秒開始才是真的聲音
    pub since: f64,
}

/// 每格幾個取樣，照 FFmpeg 的 `tak.c`。
fn unit(rate: u32, kind: u8) -> Option<u64> {
    let r = u64::from(rate);
    let n = match kind { 0 => (r * 3) >> 5, 1 => (r * 4) >> 5, 2 => (r * 6) >> 5, 3 => (r * 8) >> 5, 4 => 4096, 5 => 8192, 6 => 16384, 7 => 512, 8 => 1024, 9 => 2048, _ => 0 };
    Some(n).filter(|n| (1..=if kind < 4 { 16384 } else { r / 4 }).contains(n))
}

/// 要從第 `secs` 秒開始時，前面可以跳過多少。省不到 `least` 個位元組、看不懂的，都是 None。
///
/// 每一格都一樣長、開頭寫著第幾格，所以用猜的再逐步縮小，十次上下就找得到，不必從頭讀。
pub fn skip(src: &mut Src, at: u64, secs: f64, least: u64) -> R<Option<Skip>> {
    if src.at(at, 4)? != b"tBaK" {
        return Ok(None);
    }
    let h = head(src, at, true)?;
    let Some(each) = unit(h.rate, (h.body[1] >> 2) & 15).filter(|_| h.good && h.n > 0 && reason(&h).is_none()) else { return Ok(None) };
    let (count, stop) = (h.n.div_ceil(each), h.last.unwrap_or(src.len));
    let want = ((secs.max(0.0) * f64::from(h.rate)) as u64 / each).min(count - 1);
    // 編號只有 21 個位元
    if want < 4 || count >= 1 << 21 || stop.saturating_sub(h.first) < least {
        return Ok(None);
    }
    let same = |f: &Frame| f.info.is_some_and(|i| h.body.starts_with(&i));
    // 每兩秒左右有一格帶著規格；一次讀的要裝得下一輪
    let round = (stop - h.first) / count * (u64::from(h.rate) * 2 / each + 2);
    let chunk = (round * 3 / 2).clamp(64 << 10, 2 << 20);
    let b = src.at(h.first, chunk)?;
    let f = frames(&b, 0, count);
    if f.len() < 3 || f.iter().take(3).enumerate().any(|(i, f)| f.num != i as u64) || f[0].at != 0 || !same(&f[0]) {
        return Ok(None);
    }
    let two = f[2].at;
    let (mut lo, mut hi) = ((2, h.first + two as u64), (count, stop));
    let (mut found, mut blind, mut back) = (None, 0, 0);
    for i in 0..32 {
        let span = hi.1.saturating_sub(lo.1);
        // 前後大小差很多時一直猜不準，隔幾次就對半切
        let guess = match i % 4 {
            _ if want >= hi.0 => hi.1.saturating_sub(chunk),
            _ if blind == 2 => (lo.1 + span / 4).saturating_sub(chunk / 2),
            _ if blind == 1 => (lo.1 + span / 2).saturating_sub(chunk / 2),
            3 => (lo.1 + span / 2).saturating_sub(chunk / 2),
            // 要的那一格落在這一塊的後段，前面才有帶規格的
            _ => (lo.1 + (u128::from(span) * u128::from(want - lo.0) / u128::from(hi.0 - lo.0).max(1)) as u64).saturating_sub(chunk * 3 / 4),
        }.max(lo.1);
        let b = src.at(guess, chunk.min(stop - guess))?;
        let f = frames(&b, lo.0, count);
        let (Some(a), Some(z)) = (f.first(), f.last()) else {
            // 一整塊都認不得，換個地方再看
            blind += 1;
            if blind > 2 {
                break;
            }
            continue;
        };
        blind = 0;
        let place = |f: &Frame| (f.num, guess + f.at as u64);
        // 早一格開始，解碼的前後才接得上
        if let Some(k) = f.iter().rposition(|f| f.num < want && same(f)) {
            let near = z.num >= want || want >= hi.0 || (want - f[k].num) * each < u64::from(h.rate) * 8;
            // 後面那一格要接得上，不能剛好是碰巧像的
            if near && f.get(k + 1).is_none_or(|n| n.num == f[k].num + 1) {
                found = Some(place(&f[k]));
                break;
            }
        }
        if z.num < want {
            lo = place(z);
        }
        if a.num >= want && place(a).1 < hi.1 {
            hi = place(a);
        } else if z.num >= want {
            // 這一塊剛好跨過去，前面卻沒有帶規格的：再往前讀一塊
            hi = place(a);
            back += 1;
        }
        if hi.1 <= lo.1 || back > 4 {
            break;
        }
    }
    let Some((num, from)) = found.filter(|f| f.1 - h.first >= least) else { return Ok(None) };
    let mut out = b"tBaK\x01".to_vec();
    out.extend(&(h.body.len() as u32).to_le_bytes()[..3]);
    out.extend(&h.body);
    // 檔頭的結尾，接著是最前面兩格
    out.extend([0; 4]);
    out.extend(&b[..two]);
    let begin = out.len();
    for i in 2..num {
        let mut x = [0xff, 0xa0, 0, 0, 0, 0, 0, 0];
        x[2..5].copy_from_slice(&((i as u32) << 3).to_le_bytes()[..3]);
        let sum = crc24(&x[..5]).to_le_bytes();
        x[5..].copy_from_slice(&sum[..3]);
        out.extend(x);
    }
    // 開頭裡碰巧又像一格的話，播放核心會多數一格，時間就錯了
    let all = frames(&out[begin..], 2, count);
    if all.len() as u64 != num - 2 || all.iter().enumerate().any(|(i, f)| f.at != i * 8) {
        return Ok(None);
    }
    Ok(Some(Skip { head: out, from, end: h.last, since: (num * each) as f64 / f64::from(h.rate) }))
}

/// ID3v2、APEv2、ID3v1 逐欄合起來：沒有的欄位才看下一個。`ape` 是 APE 排在 ID3v2 前面。
/// ID3v1 永遠最後：每欄只有三十個位元組，也沒有寫編碼。TTA 也用這個。
pub(super) fn tags(src: &mut Src, ape: bool) -> R<Raw> {
    // 一個標籤寫壞時，其他的照樣讀
    fn soft<T: Default>(r: R<T>) -> R<T> {
        r.or_else(|e| if e.starts_with(UNREADABLE) { Err(e) } else { Ok(T::default()) })
    }
    let two = soft(other::texts(src))?;
    let (mut one, mut old) = (Raw::new(), Raw::new());
    if let Some(t) = soft(id3::read(src, 0))? {
        one = t.raw();
        for (k, id) in [("title", "TIT2"), ("artist", "TPE1"), ("album", "TALB"), ("date", "TDRC"), ("date", "TYER"), ("track", "TRCK"), ("genre", "TCON")] {
            if t.tail.contains(&id) {
                old.extend(one.remove_entry(k));
            }
        }
    }
    let mut out = Raw::new();
    for (k, mut v) in if ape { [two, one, old] } else { [one, two, old] }.into_iter().flatten() {
        // Takc 的「-tt "Cuesheet=@檔案"」會在內容前面多寫一個零，拆開之後第一個值是空的
        v.retain(|s| !s.trim().is_empty());
        if !v.is_empty() {
            out.entry(k).or_insert(v);
        }
    }
    Ok(out)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::tags;
    use serde_json::json;
    use std::path::Path;

    /// 自己產生的聲音（44.1 kHz、立體聲、十七個取樣），用作者的 Takc 2.3.3 編的。
    const REAL: &str = "dEJhSwENAACCRAQAAABATQkKmN0cBwsAAAAAAAAATgAAWDG0BAcAAAMDAgIa3+gDNQAALAAAAAAAUklGRmgAAABXQVZFZm10IBAAAAABAAIARKwAABCxAgAEABAAZGF0YUQAAABE59sAAAAA/6ADAAAQAIJEBAAAAEBNCQoAO9GsMv0DkwlxR14XwW79qBV71mISosnDPwYmGAWqCghMxYdSfgHgIT9B98jcct3ehfM3d0yADKAy71uu";

    fn real() -> Vec<u8> {
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, REAL).unwrap()
    }

    fn block(kind: u8, body: &[u8]) -> Vec<u8> {
        let sum = crc24(body).to_le_bytes();
        [&[kind], &(body.len() as u32 + 3).to_le_bytes()[..3], body, &sum[..3]].concat()
    }

    /// 自己組的檔頭：壓縮方法、資料種類、取樣率、位元數、聲道、取樣數。
    fn info(codec: u128, kind: u128, rate: u128, bits: u128, channels: u128, n: u128) -> Vec<u8> {
        let x = codec | 2 << 6 | 1 << 10 | n << 14 | kind << 49 | (rate - 6000) << 52 | (bits - 8) << 70 | (channels - 1) << 75;
        block(1, &x.to_le_bytes()[..10])
    }

    fn made(info: &[u8]) -> Vec<u8> {
        [b"tBaK", info, &[0; 4], &[0xff, 0xa0], &[0; 200]].concat()
    }

    pub fn saved<T>(name: &str, data: &[u8], then: impl FnOnce(&Path) -> T) -> T {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join(name);
        std::fs::write(&p, data).unwrap();
        then(&p)
    }

    pub fn ape(items: &[(&str, &[u8])]) -> Vec<u8> {
        let b: Vec<u8> = items.iter().flat_map(|(k, v)| [&(v.len() as u32).to_le_bytes()[..], &[if k.starts_with("Cover") { 2 } else { 0 }, 0, 0, 0], k.as_bytes(), &[0], v].concat()).collect();
        [&b[..], b"APETAGEX", &2000u32.to_le_bytes(), &(b.len() as u32 + 32).to_le_bytes(), &(items.len() as u32).to_le_bytes(), &[0; 12]].concat()
    }

    pub fn id3v2(list: &[(&str, &str)]) -> Vec<u8> {
        let b: Vec<u8> = list.iter().flat_map(|(id, t)| [id.as_bytes(), &[0, 0, 0, t.len() as u8 + 1, 0, 0, 3], t.as_bytes()].concat()).collect();
        [&b"ID3\x04\0\0\0\0"[..], &[(b.len() >> 7) as u8, b.len() as u8 & 127], &b].concat()
    }

    pub fn id3v1(title: &str, album: &str) -> Vec<u8> {
        let mut b = [&b"TAG"[..], &[0; 125]].concat();
        b[3..3 + title.len()].copy_from_slice(title.as_bytes());
        b[63..63 + album.len()].copy_from_slice(album.as_bytes());
        b[127] = 255;
        b
    }

    #[test]
    fn a_real_file() {
        saved("a.tak", &real(), |p| {
            let t = tags::read(p);
            assert_eq!((&t["ok"], &t["rate"], &t["bits"], &t["dur"]), (&json!(true), &json!(44100), &json!(16), &json!(0.0)));
            assert_eq!(tags::sound(p).unwrap(), Sound { codec: Codec::Tak, rate: 44100, bits: 16, channels: 2, frames: Some(17), ..Default::default() });
            assert_eq!(tags::locked(p), None);
        });
        // 後面少了一截、檔頭壞了一個位元的，取樣數不能當真
        let (cut, mut bad) = (real()[..180].to_vec(), real());
        bad[10] ^= 1;
        for data in [cut, bad] {
            assert_eq!(saved("a.tak", &data, |p| tags::sound(p).unwrap().frames), None);
        }
        // 聲音後面接著標籤的不算少一截；多一個位元組也算
        assert_eq!(saved("a.tak", &[real(), ape(&[("Title", b"x")])].concat(), |p| tags::sound(p).unwrap().frames), Some(17));
        assert_eq!(saved("a.tak", &real()[..185], |p| tags::sound(p).unwrap().frames), None);
    }

    #[test]
    fn headers() {
        for (rate, bits, channels, n) in [(8000, 8, 1, 1), (44100, 16, 2, 44100 * 3600), (48000, 24, 6, 1 << 34), (192_000, 24, 2, 5), (262_143, 24, 2, 7)] {
            let codec = if channels > 2 { 4 } else { 2 };
            saved("a.tak", &made(&info(codec, 0, rate, bits, channels, n)), |p| {
                let (t, s) = (tags::read(p), tags::sound(p).unwrap());
                assert_eq!((s.rate, s.bits, s.channels, s.frames), (rate as u32, bits as u32, channels as u32, Some(n as u64)));
                assert_eq!((&t["rate"], &t["bits"], &t["dur"]), (&json!(rate as u32), &json!(bits as u32), &json!(crate::text::round2(n as f64 / rate as f64))));
                assert_eq!(tags::locked(p), None);
            });
        }
        // 取樣數沒有寫的，不能說是零
        assert_eq!(saved("a.tak", &made(&info(2, 0, 44100, 16, 2, 0)), |p| tags::sound(p).unwrap().frames), None);
        // 前面有別的區塊、有好幾個 ID3 也一樣
        let more = [&id3v2(&[("TIT2", "一")]).repeat(2), &b"tBaK"[..], &block(3, &[7; 40_000]), &[5, 2, 0, 0, 0, 0], &info(2, 0, 96000, 24, 2, 96000), &[0; 4]].concat();
        saved("a.tak", &more, |p| assert_eq!((&tags::read(p)["dur"], tags::sound(p).unwrap().frames), (&json!(1.0), Some(96000))));
    }

    /// 解不開的要說為什麼，歌名照樣看得到。
    #[test]
    fn ones_that_cannot_play() {
        for (codec, kind, bits, channels, says) in [
            (0, 0, 16, 2, Some("舊版")), (1, 0, 16, 2, Some("舊版")), (2, 0, 16, 2, None), (4, 0, 24, 6, None), (4, 0, 24, 1, None),
            (3, 0, 16, 2, Some("少見")), (2, 1, 16, 2, Some("少見")), (2, 0, 20, 2, Some("少見")), (2, 0, 16, 3, Some("少見")), (4, 0, 24, 7, Some("少見")),
        ] {
            saved("a.tak", &[made(&info(codec, kind, 44100, bits, channels, 44100)), ape(&[("Title", "歌名".as_bytes())])].concat(), |p| {
                let (why, t) = (tags::locked(p), tags::read(p));
                assert!(why.is_some() == says.is_some() && why.unwrap_or_default().contains(says.unwrap_or_default()), "{codec} {kind} {bits} {channels} {why:?}");
                assert_eq!((&t["ok"], t["err"].as_str(), &t["title"]), (&json!(why.is_none()), why, &json!("歌名")));
            });
        }
    }

    /// 整軌：一個 `.tak`，CUE、記錄、封面都在檔尾。
    #[test]
    fn tags_at_the_end() {
        let cue = "FILE \"a.wav\" WAVE\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\n";
        let picture = [&b"Cover Art (Front).png\0\x89PNG\r\n\x1a\n"[..], &[7; 40_000]].concat();
        let all = ape(&[("Title", "歌名".as_bytes()), ("ARTIST", "東山奈央\0小倉唯".as_bytes()), ("Year", b"2017"), ("replaygain_track_gain", b"-7.25 dB"),
                        ("Cuesheet", cue.as_bytes()), ("LOG", b"EAC"), ("Cover Art (Front)", &picture)]);
        for data in [[&real()[..], &all].concat(), [&real()[..], &all, &id3v1("Old", "Old Album")].concat(), [&id3v2(&[("TIT2", "前面"), ("TPUB", "廠牌")])[..], &real(), &all].concat()] {
            saved("a.tak", &data, |p| {
                let t = tags::read(p);
                assert_eq!((&t["title"], &t["artist"], &t["year"], tags::gains(p).track), (&json!("歌名"), &json!(["東山奈央", "小倉唯"]), &json!(2017), Some(-7.25)));
                assert_eq!((tags::sheet(p).as_deref(), tags::picture(p).map(|d| d.len())), (Some(cue), Some(40_008)));
            });
        }
        // Takc 的「-tt "Cuesheet=@檔案"」會在前面多寫一個零
        let odd = [&real()[..], &ape(&[("Cuesheet", format!("\0{cue}").as_bytes())])].concat();
        assert_eq!(saved("a.tak", &odd, tags::sheet).as_deref(), Some(cue));
    }

    /// 三種標籤都有時：TAK 先看 APE，再看 ID3v2；ID3v1 只補沒有的。
    #[test]
    fn many_tags() {
        let (two, one) = (id3v2(&[("TIT2", "前面"), ("TPUB", "廠牌")]), id3v1("Old", "Old Album"));
        for (data, title, album, label) in [
            ([&two[..], &real(), &ape(&[("Title", "歌名".as_bytes())]), &one].concat(), "歌名", "Old Album", "廠牌"),
            ([&two[..], &real(), &one].concat(), "前面", "Old Album", "廠牌"),
            ([&real()[..], &one].concat(), "Old", "Old Album", ""),
        ] {
            saved("a.tak", &data, |p| {
                let t = tags::read(p);
                assert_eq!((t["title"].as_str(), t["album"].as_str(), t["label"].as_str().unwrap_or_default()), (Some(title), Some(album), label));
            });
        }
    }

    /// 自己組的長檔：每格開頭是真的，裡面是認得出第幾格的東西。`size` 決定每格多大。
    fn long(count: u64, every: u64, size: impl Fn(u64) -> usize) -> (Vec<u8>, Vec<(usize, bool)>) {
        // 8 kHz、單聲道、16 位元，一格 1000 個取樣；最後一格只有 7 個
        let block = info(2, 0, 8000, 16, 1, u128::from((count - 1) * 1000 + 7));
        let mut out = [b"tBaK", &block[..], &[0; 4]].concat();
        let mut at = Vec::new();
        for i in 0..count {
            let mut h = [&[0xff, 0xa0][..], &((i as u32) << 3 | if i % every == 0 { 2 } else { 0 } | u32::from(i + 1 == count)).to_le_bytes()[..3]].concat();
            if i + 1 == count {
                h.extend([6, 0]);
            }
            if i % every == 0 {
                h.extend(&block[4..14]);
                h.push(0);
            }
            let sum = crc24(&h).to_le_bytes();
            h.extend(&sum[..3]);
            at.push((out.len(), i % every == 0));
            out.extend(h);
            // 裡面也有碰巧像同步字的
            out.extend((0..size(i)).map(|k| if k % 97 == 5 { 0xff } else if k % 97 == 6 { 0xa0 } else { (k as u64 * 31 + i) as u8 }));
        }
        (out, at)
    }

    /// 找到的那一格真的是帶規格的、在要的前面、離得不遠；替身裡每一格都數得到。
    #[test]
    fn finds_the_frame_without_reading_everything() {
        let quiet = |i: u64| if (200..4000).contains(&i) { 3 } else { 1500 };
        type Size = Box<dyn Fn(u64) -> usize>;
        let kinds: [(&str, Size); 4] = [("一樣大", Box::new(|_| 1500)), ("中間很長的無聲", Box::new(quiet)), ("後面才大", Box::new(|i| if i < 5000 { 20 } else { 3000 })), ("忽大忽小", Box::new(|i| (i * 7919 % 3000) as usize))];
        for (name, size) in kinds {
            let (data, at) = long(6000, 16, size);
            for front in [Vec::new(), id3v2(&[("TIT2", "前面")])] {
                let all = [&front[..], &data, &ape(&[("Title", b"x")]), &id3v1("Old", "Old")].concat();
                for want in [17, 32, 33, 199, 215, 2500, 3999, 4001, 4100, 5990, 5998, 5999] {
                    for secs in [want as f64 / 8.0, want as f64 / 8.0 + 0.1, want as f64 / 8.0 + 0.1249] {
                        let mut src = Src::memory(all.clone());
                        let s = skip(&mut src, front.len() as u64, secs, 0).unwrap().unwrap_or_else(|| panic!("{name} {want}"));
                        let k = (s.since * 8.0).round() as usize;
                        assert_eq!((s.from, at[k].1), ((front.len() + at[k].0) as u64, true), "{name} {want}");
                        assert!(k < want && want - k <= 33.max(if name == "一樣大" { 17 } else { 64 }), "{name}：要 {want}，從 {k}");
                        let f = frames(&s.head[25..], 0, 6000);
                        assert!(f.len() == k && f.iter().enumerate().all(|(i, f)| f.num == i as u64), "{name} {want}");
                    }
                }
            }
        }
        // 太前面的、省不到什麼的；超過結尾的算最後一格
        let (data, _) = long(6000, 16, |_| 1500);
        let ask = |b: &[u8], secs: f64, least: u64| skip(&mut Src::memory(b.to_vec()), 0, secs, least).unwrap();
        assert!(ask(&data, 0.4, 0).is_none() && ask(&data, 100.0, 4 << 20).is_none() && ask(&data, 700.0, 4 << 20).is_some());
        assert_eq!(ask(&data, 1e9, 0).unwrap().since, 5984.0 / 8.0);
        // 最後面少一截、中間壞掉一段：照樣找得到，或老實說找不到
        assert!(ask(&data[..data.len() / 2], 300.0, 0).is_some() && ask(&data[..data.len() / 2], 700.0, 0).is_none_or(|s| s.from < data.len() as u64 / 2));
        let mut bad = data.clone();
        bad[4_000_000..4_300_000].fill(0);
        for secs in [300.0, 330.0, 345.0, 355.0, 600.0] {
            if let Some(s) = ask(&bad, secs, 0) {
                assert!(s.since < secs && frame(&bad, s.from as usize).is_some_and(|f| f.info.is_some() && f.num as f64 / 8.0 == s.since), "{secs}");
            }
        }
        // 檔頭壞了、規格和裡面的不一樣、不是 TAK 的
        let mut odd = data.clone();
        odd[10] ^= 1;
        assert!(ask(&odd, 300.0, 0).is_none() && ask(&[0; 100_000], 300.0, 0).is_none() && ask(&data[..60], 300.0, 0).is_none() && ask(&long(3, 1, |_| 10).0, 9.0, 0).is_none());
        let other = [&[b"tBaK", &info(2, 0, 8000, 16, 1, 5_999_008)[..], &[0; 4]].concat()[..], &data[25..]].concat();
        assert!(ask(&other, 300.0, 0).is_none());
    }

    /// 網路上每一次來回都要等：70 分鐘的整軌，十次上下就要找到。
    #[cfg(target_os = "linux")]
    #[test]
    fn a_few_reads_are_enough() {
        let (data, _) = long(33_600, 16, |i| 3000 + (i * 7919 % 2500) as usize);
        saved("a.tak", &data, |p| {
            let count = || std::fs::read_to_string("/proc/thread-self/io").unwrap().lines().filter_map(|l| l.strip_prefix("syscr: ").or(l.strip_prefix("rchar: "))?.parse::<u64>().ok()).collect::<Vec<_>>();
            for secs in [500.0, 2100.0, 4100.0] {
                let mut src = Src::open(p).unwrap();
                let a = count();
                assert!(skip(&mut src, 0, secs, 4 << 20).unwrap().is_some());
                let b = count();
                println!("{secs}：讀 {} 次，{} KB", b[1] - a[1], (b[0] - a[0]) / 1024);
                assert!(b[1] - a[1] <= 14 && b[0] - a[0] < 2 << 20, "{secs} {a:?} {b:?}");
            }
        });
    }

    /// 長度寫得比檔案還大、一直沒有結尾的，要馬上放棄。
    #[test]
    fn broken_headers() {
        let long = [&b"tBaK"[..], &[1, 0xff, 0xff, 0xff], &[0; 50]].concat();
        let endless = [&b"tBaK"[..], &[5, 0, 0, 0].repeat(100_000)].concat();
        for data in [long, endless, b"tBaK".to_vec(), [&b"tBaK"[..], &[1, 2, 0, 0, 1, 2, 0, 0, 0, 0]].concat()] {
            saved("a.tak", &data, |p| {
                assert_eq!((&tags::read(p)["ok"], tags::sound(p).unwrap(), tags::locked(p)), (&json!(false), Sound::default(), Some("不支援這種檔案")));
            });
        }
    }
}
