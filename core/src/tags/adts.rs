//! `.aac`：沒有外殼的 AAC，一格一格接著（ADTS）。標籤是檔頭的 ID3v2，或檔尾的 APEv2、ID3v1。
use super::reader::*;
use super::{clean, id3, other, Codec, Parsed, Raw, Sound};

const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
/// 開頭最多跳過這麼長的垃圾
const JUNK: u64 = 64 << 10;
/// 不超過這個大小的整個走一遍，每一格都數到才準：安靜的地方一秒只有幾百個位元組，只看幾處很容易錯過。一首歌都在這裡面
const WHOLE: u64 = 32 << 20;
/// 整個走一遍時一次讀多少
const PIECE: u64 = 4 << 20;
/// 更大的檔案平均取這麼多處，每處這麼長
const SPOTS: u64 = 128;
const SPOT: u64 = 64 << 10;

struct Frame {
    /// 同一段聲音裡每一格都相同的部分：版本、類型、取樣率、聲道
    same: [u8; 3],
    len: usize,
    rate: u32,
    channels: u32,
    samples: u32,
}

fn frame(b: &[u8]) -> Option<Frame> {
    let &[0xff, b1, b2, b3, b4, b5, b6, ..] = b else { return None };
    let len = usize::from(b3 & 3) << 11 | usize::from(b4) << 3 | usize::from(b5) >> 5;
    let rate = *RATES.get(usize::from(b2 >> 2 & 15))?;
    // 沒有檢查碼的檔頭是七個位元組，有的是九個
    if b1 & 0xf6 != 0xf0 || len <= if b1 & 1 == 1 { 7 } else { 9 } {
        return None;
    }
    let channels = match b2 << 2 & 4 | b3 >> 6 { 7 => 8, n => n.into() };
    Some(Frame { same: [b1, b2 & 0xfd, b3 & 0xc0], len, rate, channels, samples: 1024 * (u32::from(b6 & 3) + 1) })
}

/// 同步字很短，別的檔案裡也會碰巧出現；接著四格都對得上，或只有兩三格就剛好到檔尾、接著標籤的才算。
fn sure(b: &[u8], eof: bool) -> bool {
    let (mut at, mut first, mut n) = (0, None, 0);
    while let Some(f) = b.get(at..).and_then(frame).filter(|f| first.is_none_or(|s| s == f.same)) {
        (first, n) = (Some(f.same), n + 1);
        if n == 4 {
            return true;
        }
        at += f.len;
    }
    let rest = b.get(at..).unwrap_or_default();
    n >= 2 && if at >= b.len() { eof } else { [&b"TAG"[..], b"APETAGEX", b"ID3"].iter().any(|t| rest.starts_with(t)) }
}

/// 下一個聲音的開頭。
fn next(b: &[u8], from: usize, eof: bool) -> Option<usize> {
    (from..b.len()).find(|i| b[*i] == 0xff && sure(&b[*i..], eof))
}

/// 聲音真正的開頭；多半就在 `at`，偶爾前面有一小段垃圾。
fn sync(src: &mut Src, at: u64) -> R<Option<u64>> {
    let ends = |b: &[u8], src: &Src| at + b.len() as u64 >= src.len;
    let b = src.at(at, 8 << 10)?;
    if sure(&b, ends(&b, src)) {
        return Ok(Some(at));
    }
    // 原本的格式照以前的樣子，不往後找
    if !src.new {
        return Ok(None);
    }
    let b = src.at(at, JUNK)?;
    Ok(next(&b, 0, ends(&b, src)).map(|i| at + i as u64))
}

pub fn is(src: &mut Src, at: u64, h: &[u8]) -> R<bool> {
    // MP3 的同步字是同一個，差在後面兩個位元
    let mpeg = matches!(*h, [0xff, b, ..] if b & 0xe0 == 0xe0 && b & 6 != 0);
    Ok(!mpeg && (src.new || h.len() >= 7 && frame(h).is_some()) && sync(src, at)?.is_some())
}

/// 檔尾的 APEv2 從哪裡到哪裡，後面可能還有 ID3v1。
fn ape(src: &mut Src) -> R<Option<(u64, u64)>> {
    let last = src.len - tail(src)?;
    let Some(at) = last.checked_sub(32) else { return Ok(None) };
    let h = src.at(at, 32)?;
    if !h.starts_with(b"APETAGEX") {
        return Ok(None);
    }
    let start = last.saturating_sub(le32(&h, 12)?.into());
    // 前面的標頭可有可無，長度不含它
    let head = start >= 32 && src.at(start - 32, 8)? == b"APETAGEX";
    Ok(Some((if head { start - 32 } else { start }, last)))
}

/// 檔尾的 ID3v1 有多長。
fn tail(src: &mut Src) -> R<u64> {
    let at = src.len.saturating_sub(128);
    Ok(if at > 0 && src.at(at, 3)? == b"TAG" { 128 } else { 0 })
}

/// 沿著 `b` 走，回傳有幾秒、走到哪裡。中間接不起來就往後找；最後一格不完整的不算。
fn walk(b: &[u8], eof: bool) -> (f64, usize) {
    let (mut secs, mut at) = (0.0, 0);
    while at < b.len() {
        let Some(f) = frame(&b[at..]) else {
            // 剩下的不夠一個檔頭，交給下一段
            if b.len() - at < 7 && !eof {
                break;
            }
            let Some(i) = next(b, at + 1, eof) else { return (secs, b.len()) };
            at = i;
            continue;
        };
        if f.len > b.len() - at {
            break;
        }
        secs += f64::from(f.samples) / f64::from(f.rate);
        at += f.len;
    }
    (secs, at)
}

/// ADTS 沒有寫總長度，而且一格多長一直在變，只看開頭的位元率會差很多。
fn seconds(src: &mut Src, start: u64, end: u64) -> R<f64> {
    let (mut secs, size) = (0.0, end.saturating_sub(start));
    if size <= WHOLE {
        let mut at = start;
        while at < end {
            let n = PIECE.min(end - at);
            let (s, i) = walk(&src.at(at, n)?, at + n == end);
            secs += s;
            // 走不動就是最後一格不完整
            if i == 0 {
                break;
            }
            at += i as u64;
        }
        return Ok(secs);
    }
    let mut used = 0;
    for i in 0..SPOTS {
        let b = src.at(start + (size - SPOT) * i / (SPOTS - 1), SPOT)?;
        let Some(from) = next(&b, 0, false) else {
            used += b.len();
            continue;
        };
        let (s, to) = walk(&b[from..], false);
        secs += s;
        used += to;
    }
    Ok(secs * size as f64 / used.max(1) as f64)
}

/// 高頻另外存的（HE-AAC），解出來的取樣率是檔頭寫的兩倍。檔頭不會說，要看每一格最後面有沒有那一段。
/// FFmpeg 只看第一格決定；一格可能碰巧看起來像，所以要大部分都有。
fn doubled(src: &mut Src, start: u64) -> R<bool> {
    let b = src.at(start, 16 << 10)?;
    let (mut at, mut seen) = (0, Vec::new());
    while let Some((f, d)) = b.get(at..).and_then(|b| frame(b).and_then(|f| Some((b.get(..f.len)?, f.len)))) {
        if seen.len() == 16 {
            break;
        }
        seen.push(split(f));
        at += d;
    }
    let n = seen.iter().filter(|x| **x).count();
    Ok(seen.first() == Some(&true) && n * 4 >= seen.len() * 3)
}

/// 一格從後面往前看：結尾的三個 1，再前面是一段一段的附加資料。種類 13、14 的是高頻，後面可能還有湊長度用的。
fn split(f: &[u8]) -> bool {
    let bits = |at: usize, n: usize| (at..at + n).fold(0usize, |v, i| v << 1 | usize::from(f[i / 8] >> (7 - i % 8) & 1));
    // 最後湊滿一個位元組的那幾個位元，有的編碼程式沒有填零
    let mut ends: Vec<usize> = (3..11).filter_map(|n| (f.len() * 8).checked_sub(n)).filter(|e| bits(*e, 3) == 7).collect();
    // 每一段的長度寫在前面，從後面只能一種一種試；試錯的很快就接不下去
    for i in 0..64 {
        let Some(&end) = ends.get(i) else { break };
        for n in 1..270 {
            // 名稱三個位元，長度四個；長度放不下的再加八個
            let head = if n < 15 { 7 } else { 15 };
            let Some(at) = end.checked_sub(n * 8 + head).filter(|at| *at >= 56) else { break };
            if if n < 15 { bits(at, 7) == 6 << 4 | n } else { bits(at, 15) == (6 << 4 | 15) << 8 | (n - 14) } {
                if matches!(bits(at + head, 4), 13 | 14) {
                    return true;
                }
                ends.push(at);
            }
        }
    }
    false
}

pub fn read(src: &mut Src, at: u64) -> R<Parsed> {
    let start = sync(src, at)?.ok_or("找不到 AAC 聲音")?;
    let f = frame(&src.at(start, 16)?).ok_or("找不到 AAC 聲音")?;
    let rate = f.rate * if doubled(src, start)? { 2 } else { 1 };
    let raw = words(src, at, false)?;
    let dur = if src.brief { 0.0 } else { let end = match ape(src)? { Some(t) => t.0, None => src.len - tail(src)? }; seconds(src, start, end)? };
    Ok(Parsed { raw, dur, rate: rate.into(), ..Default::default() })
}

pub fn sound(src: &mut Src, at: u64) -> R<Sound> {
    let start = sync(src, at)?.ok_or("找不到 AAC 聲音")?;
    let f = frame(&src.at(start, 16)?).ok_or("找不到 AAC 聲音")?;
    let high = doubled(src, start)?;
    // 24000 以下的 `feed::wave` 自己會乘二，這裡照檔頭寫的
    let rate = if high && f.rate > 24000 { f.rate * 2 } else { f.rate };
    // 單聲道又有高頻的，FFmpeg 一律解成立體聲
    let channels = if high && f.channels == 1 { 2 } else { f.channels };
    Ok(Sound { codec: Codec::Aac, rate, channels, ..Default::default() })
}

pub fn locked(_src: &mut Src, _at: u64) -> R<Option<&'static str>> {
    Ok(None)
}

/// 標籤寫壞的當作沒有；檔案讀不到的要往外傳。
fn soft<T: Default>(r: R<T>) -> R<T> {
    match r {
        Err(e) if !e.starts_with(UNREADABLE) => Ok(T::default()),
        r => r,
    }
}

/// 聲音在 `at` 開始的檔案，前後的標籤合在一起，每一欄先找到的算數。`first`：檔尾的 APEv2 是正式的標籤，比前面的 ID3v2 優先。
/// ID3v1 每欄只有三十個位元組，也沒有寫編碼，都沒有時才用。
pub(super) fn words(src: &mut Src, at: u64, first: bool) -> R<Raw> {
    let (mut found, mut last, mut tags) = (Vec::new(), None, vec![0]);
    // 可能疊好幾個。先看好各在哪裡再讀：讀一個就會去看一次檔尾
    for i in 0..16 {
        let h = src.at(tags[i], 10)?;
        if tags[i] >= at || h.len() < 10 {
            break;
        }
        tags.push(tags[i] + 10 + u64::from(id3::padded(&h[6..])));
    }
    // 最後一個是聲音的開頭，在那裡讀到的是檔尾的 ID3v1；前面讀到過就不用
    for (i, pos) in tags.iter().enumerate() {
        if i + 1 == tags.len() && !found.is_empty() {
            break;
        }
        let Some(tag) = soft(id3::read(src, *pos))? else { continue };
        let mut raw = tag.raw();
        if !tag.tail.is_empty() {
            let mut v1 = raw.clone();
            let from = |k: &str| [("title", "TIT2"), ("artist", "TPE1"), ("album", "TALB"), ("date", "TDRC"), ("date", "TYER"), ("track", "TRCK"), ("genre", "TCON")].iter().any(|x| x.0 == k && tag.tail.contains(&x.1));
            v1.retain(|k, _| from(k));
            raw.retain(|k, _| !from(k));
            last = last.or(Some(v1));
        }
        found.push(raw);
    }
    // 沒有的話不要叫它找：它會回頭看檔案的開頭，網路資料夾就多一個來回
    if ape(src)?.is_some() {
        let more = soft(other::texts(src))?;
        found.insert(if first { 0 } else { found.len() }, more);
    }
    let mut out = Raw::new();
    for (k, v) in found.into_iter().chain(last).flatten().filter(|x| !clean(&x.1).is_empty()) {
        out.entry(k).or_insert(v);
    }
    Ok(out)
}

/// 隨機改幾個位元組、截斷、插入，都不能當掉或卡住。
#[cfg(test)]
pub(super) fn torture(good: &[&[u8]], all: impl Fn(&mut Src, u64)) {
    let mut rng = fastrand::Rng::with_seed(7);
    for i in 0..10_000 {
        let mut b = good[i % good.len()].to_vec();
        for _ in 0..rng.usize(1..8) {
            let at = rng.usize(0..b.len().max(1)).min(rng.usize(1..=b.len().max(1)));
            match rng.u8(0..8) {
                0 => b.truncate(at),
                1 => drop(b.splice(at..at, (0..rng.usize(1..40)).map(|_| rng.u8(..)).collect::<Vec<_>>())),
                2 => drop(b.drain(at..(at + rng.usize(1..40)).min(b.len()))),
                3 => b.iter_mut().skip(at).take(rng.usize(1..12)).for_each(|x| *x = 0xff),
                _ => if let Some(x) = b.get_mut(at) { *x = rng.u8(..) },
            }
        }
        let at = rng.u64(0..4) / 3 * 10;
        // 別的程式正忙時偶爾會停一下，所以慢的再量幾次
        let quick = (0..5).any(|_| {
            let mut src = Src::memory(b.clone());
            src.new = true;
            let t = std::time::Instant::now();
            all(&mut src, at);
            t.elapsed().as_millis() < 100
        });
        assert!(quick, "第 {i} 個太慢");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use serde_json::{json, Value};

    /// 自己產生的聲音，用 `fdkaac` 編的五格：單聲道的 HE-AAC（檔頭寫 22050），以及真的是 22050 的。
    const HE: &str = "//FcQBFidAFAIoCjVu8AAQAAAAAAOAb2QQpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaXv/xXEAagigBHJeYTZlhrbMrbjm20Is2ql84sB77fcQH59hKW1opVoCrRSA/mAAIs/JkPr+oF0FiaEk1pt4dARJnCJkwjC4HvwKShUhurmL+VZ8jebqkZMfb4CB01qeZX46G5UZ0KJNuriQnm486HspRE51lhHEZoAaAnfqx38Mzisdw6XU5fLv5eTe2qMffxZcjZ76BbdDjpU6m/VE4Z/eTLT1HJqaXPRp35wtpL0SnyBxEeUcLzaezmnbXQqkm5+XtDDw5h4/7vbHRoEAAAAAACtHA//FcQBdh/AFA86xkezpRQgEsK2GI8gCAQDzKHJjyYZ+JMJI+EyZqg1PYl3F9S0NdICLgf8vi/mPwfSnLnif/n9/9f4vf7AuHqJk/Ls6+OUN/rHoqjhQy2jHBTuYzNzRY+N0mckpgxQ6dvlAK6IqtDZ2Z/WziH94ea4dIfY94NqqLRwdG0Z//DRFk6K5oK/zHk2gNxP+bR0ZzeiSAoKaWrvGb6osqb7zPD1bwHReSSKqAAAT5kSAGBIOxjv/xXEAX4cgBPDOsIDJFpEiNAIqB3Yr2bCBKhAS0Nt/VDOrXA/64gBjESBH2YYMhXWFhUL415t/MJBLQ4SIx2kWux1EGXQEwiot5ATCD3EFl6s+D67gBw+aZrvOTXr/YKokCNB5iiyCm4oI588qdrRIWcrViNLlyGxyeVUzQjjFb2Z9K4W5NxMlV+6946Y/k4hDpAP2Smx6cRL2A3+TjVdsh4FzdyZUvQCCOoMybW8B01OSSfKnBYTJAFEGbBgA4//FcQBbBnAE8M6wuywiOzEhDiEAAVW7U6oAQAlobyBTZSJTdlKROW/+cmqz95QjnvYBojEx8Y/UfqP+kiMlSiwYtZhlUcrCogedxdlEACuwHrnZHZHhkdvtYFLQR64kIR/8rFcez5dBGQs7DgKhihSgTi2OGSynYERMOcRzskgyQZBiXE+i7wYGjB5VApPwjgFiSP3BAoGSgtQio48NFOd9wAbwLTU5JL8qVltCbmjYAwCqAAwc=";
    const LC: &str = "//FcgBFiuCERRQAUUAFG9sEKWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaWlpaXv/xXIAeYnwhTMzMAOggAwBNHA5pj0hsoxYS27DHnz/VA/x7Ff/B8a+r1/4H/kVaRrQFW2KuiBHrgEDXAIGtAQifPoeplR1/6jDrzwQ1VAW9nRY5+B05ffZGueddm6pmtMrNarbDYtfZEMRqhEwWyND+DCU49DiGTHWy6tj0p/mf22+72Ox+QWDAachVwC5rQFWikARY177sl24NDMMHvjHtO+birjNdXOfJ21KuLj8NBGqIXPu6/leC1gJiK3oPvkbC7EUg4K4IV1yzpxqzpQ1/bGcK1eI6A/o/JIw4UNkkz9ittMYLsIoG00TpQyW+1P1UOP/xXIAZAlwhegggYAAABNom0AYghAB4HbaP+VrLGHh8QAAFYFBQVa//FBVDJmqMmqMqe0lT1tPrjGgQbGpu2Ph/5uuN1/r/yfdea22wLh0+4pLGabGMiO0AcqA0MACwDzKHNSZMYWlT5/mxn/ZcS2NhWR9J9kbr5sPDFhLv1EqX01nlvN1hnykqGG9yBbHGCtJiZMiroglS8c/YwUCnTgjq/RMO2hsfpoarrFiPsSGHHQGm6gEwv/qTDtfjPFFWsSqQk3Wgi2mH//FcgBeiRCEaCAAAQAAFIDRDZiCE25R7AxM10Sppbp2Yd5ZOB1ndoLeBJoPbu2Mrg63vjsjNGOft+y3Z3T0thNlhFZMQYQgePIAAEqFg30rjUUrHjza0H5okij8oYWYPPfQV7p4NfjvORPsyji3PWwJh7UPnTapm4QQvUNNbTP3HCQxg7kZtLOg8/FKHPyccLAMMVyGgYkojxS4IG3wp7L9MPCggiIHqOZ2inuXEpHuBTuliuOQH624DXSn4//FcgBZiMCEaCAAEAAAFQEbMERllrIQxgRxpTEnuXYvGv139btH7F2X0B0H1R0npr7Z987o2Jox+Ma8QAq3ZYhGSRSRECDrQAAAAEB7KQCCJTdhSCxmcTJjqdqmjnvA/yaNInMCqwwCCOeJBk//LN55ei69VJ0Lw1QlVdKWVSWL545tnVg9t7UL2xmS2i+MZa0epA9CWzjKb06XoqBnxtg+TYqnDKI55yR8ZcYdmh75dT8A=";

    fn real(s: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(s).unwrap()
    }

    /// 一格 44100、立體聲，長度是 `n`。
    fn one(n: usize) -> Vec<u8> {
        let mut b = vec![0x55; n];
        b[..7].copy_from_slice(&[0xff, 0xf1, 0x50, 0x80 | (n >> 11) as u8, (n >> 3) as u8, (n as u8 & 7) << 5 | 0x1f, 0xfc]);
        b
    }

    fn many(n: usize) -> Vec<u8> {
        (0..n).flat_map(|i| one(20 + i * 37 % 700)).collect()
    }

    fn id3(id: &[u8; 4], v: &str) -> Vec<u8> {
        let n = v.len() as u8 + 1;
        [&b"ID3\x04\0\0\0\0\0"[..], &[n + 10], id, &[0, 0, 0, n, 0, 0, 3], v.as_bytes()].concat()
    }

    fn ape(list: &[(&str, &str)]) -> Vec<u8> {
        let b: Vec<u8> = list.iter().flat_map(|(k, v)| [&(v.len() as u32).to_le_bytes()[..], &[0; 4], k.as_bytes(), &[0], v.as_bytes()].concat()).collect();
        let edge = |flag: u32| [&b"APETAGEX"[..], &2000u32.to_le_bytes(), &(b.len() as u32 + 32).to_le_bytes(), &(list.len() as u32).to_le_bytes(), &flag.to_le_bytes(), &[0; 8]].concat();
        [edge(0xa000_0000), b.clone(), edge(0x8000_0000)].concat()
    }

    fn v1() -> Vec<u8> {
        let mut b = [&b"TAG"[..], &[0; 125]].concat();
        for (at, t) in [(3, "V1 title"), (33, "V1 artist"), (63, "V1 album"), (93, "1999")] {
            b[at..at + t.len()].copy_from_slice(t.as_bytes());
        }
        b
    }

    fn saved<T>(name: &str, b: &[u8], f: impl Fn(&std::path::Path) -> T) -> T {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join(name);
        std::fs::write(&p, b).unwrap();
        f(&p)
    }

    fn read(b: &[u8]) -> Value {
        saved("檔名.aac", b, crate::tags::read)
    }

    fn secs(b: &[u8]) -> f64 {
        saved("a.aac", b, crate::tags::gains).seconds
    }

    fn near(a: f64, frames: usize) -> bool {
        (a - frames as f64 * 1024.0 / 44100.0).abs() < 1e-6
    }

    #[test]
    fn length_counts_every_frame() {
        let a = many(3000);
        assert!(near(secs(&a), 3000));
        // 開頭有垃圾、中間插了別的東西、最後一格被切斷、後面有標籤
        assert!(near(secs(&[&[7; 5000][..], &a].concat()), 3000));
        assert!(near(secs(&[&a[..], &id3(b"TIT2", "x"), &a].concat()), 6000));
        assert!(near(secs(&a[..a.len() - 5]), 2999));
        // 標籤裡剛好有像聲音的東西也不算
        let odd = String::from_utf8(vec![b'x'; 9000]).unwrap();
        assert!(near(secs(&[&a[..], &ape(&[("Title", "曲"), ("Comment", &odd)]), &v1()].concat()), 3000));
        let t = read(&a);
        assert_eq!((&t["ok"], &t["rate"], &t["bits"], &t["title"]), (&json!(true), &json!(44100), &json!(0), &json!("檔名")));
    }

    /// 大檔案只看一部分，讀的次數與長度都有上限；中等的整個走完，一次讀 4 MB。
    #[cfg(target_os = "linux")]
    #[test]
    fn big_files_are_sampled() {
        let io = || {
            let s = std::fs::read_to_string("/proc/thread-self/io").unwrap();
            let get = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)?.trim().parse::<u64>().ok()).unwrap();
            (get("syscr:"), get("rchar:"))
        };
        // 看次數本身也要讀一次以上
        let idle = { let a = io(); let b = io(); (b.0 - a.0, b.1 - a.1) };
        for (n, times, most) in [(20_000, 4, 8), (200_000, SPOTS + 2, 9)] {
            let a = [id3(b"TIT2", "曲"), many(n)].concat();
            let (got, count, bytes) = saved("a.aac", &a, |p| {
                let start = io();
                let got = crate::tags::gains(p).seconds;
                let end = io();
                (got, end.0 - start.0 - idle.0, end.1 - start.1 - idle.1)
            });
            let real = n as f64 * 1024.0 / 44100.0;
            assert!((got - real).abs() < real * 0.005 && count <= times && bytes < most << 20, "{n} {got} {real} {count} {bytes}");
            assert!(n > 100_000 || near(got, n));
        }
    }

    /// 解出來的取樣率是檔頭寫的兩倍，單聲道的會變成立體聲（mpv 0.41 實際解過）；本來就是低取樣率的不能跟著加倍。
    #[test]
    fn high_band_doubles_the_rate() {
        for (data, rate, channels) in [(HE, 44100, 2), (LC, 22050, 2)] {
            let b = real(data);
            assert_eq!(read(&b)["rate"], rate);
            assert!((secs(&b) - 5.0 * 1024.0 / 22050.0).abs() < 1e-6);
            let s = saved("a.aac", &b, |p| crate::tags::sound(p).unwrap());
            // 給播放機的照檔頭寫的，`feed::wave` 才不會乘兩次
            assert_eq!(s, Sound { codec: Codec::Aac, rate: 22050, channels, ..Default::default() });
        }
    }

    #[test]
    fn only_real_adts_counts() {
        let is = |b: &[u8], new: bool| {
            let mut src = Src::memory(b.to_vec());
            src.new = new;
            super::is(&mut src, 0, &b[..b.len().min(16)]).unwrap()
        };
        let a = many(10);
        assert!(is(&a, true) && is(&a, false) && is(&[&[0; 300][..], &a].concat(), true));
        // 只有兩格也算，但要剛好到檔尾或接著標籤
        let two = [one(100), one(200)].concat();
        assert!(is(&two, true) && is(&[&two[..], &v1()].concat(), true) && !is(&[&two[..], &[1; 500]].concat(), true));
        assert!(!is(&one(100), true) && !is(&[&one(100)[..], &[1; 500]].concat(), true) && !is(b"", true) && !is(&[0xff; 5000], true));
        // 原本的格式前面有別的東西時，不會變成 AAC
        assert!(!is(&[&[0; 300][..], &a].concat(), false));
        let mp3 = [&[0xff, 0xfb, 0x90, 0][..], &[0; 413]].concat().repeat(8);
        assert!(!is(&mp3, true));
        assert_eq!(saved("a.aac", &mp3, crate::tags::read)["dur"], 0.21);
    }

    #[test]
    fn tags_in_order() {
        let a = many(20);
        let ape = ape(&[("Title", "APE 曲"), ("Artist", "甲\0乙"), ("Cuesheet", "FILE"), ("REPLAYGAIN_TRACK_GAIN", "-7.50 dB")]);
        let two = [id3(b"TIT2", "第一個"), id3(b"TALB", "第二個"), a.clone(), ape.clone(), v1()].concat();
        let t = read(&two);
        assert_eq!((&t["title"], &t["artist"], &t["album"], &t["year"]), (&json!("第一個"), &json!(["甲", "乙"]), &json!("第二個"), &json!(1999)));
        assert_eq!(saved("a.aac", &two, crate::tags::sheet).as_deref(), Some("FILE"));
        assert_eq!(saved("a.aac", &two, crate::tags::gains).track, Some(-7.5));
        let t = read(&[&a[..], &v1()].concat());
        assert_eq!((&t["title"], &t["artist"], &t["album"]), (&json!("V1 title"), &json!(["V1 artist"]), &json!("V1 album")));
    }

    /// 副檔名是 `.aac`、內容是 MP4 的，和 `.m4a` 讀到的一樣。
    #[test]
    fn mp4_named_aac() {
        let boxed = |name: &[u8], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes()[..], name, body].concat();
        let title = boxed(b"\xa9nam", &boxed(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], "曲".as_bytes()].concat()));
        let meta = boxed(b"meta", &[&[0; 4][..], &boxed(b"ilst", &title)].concat());
        let b = [boxed(b"ftyp", b"M4A mp42"), boxed(b"moov", &boxed(b"udta", &meta)), boxed(b"mdat", &[0; 3000])].concat();
        let t = read(&b);
        assert_eq!((&t["title"], &t["ok"]), (&json!("曲"), &json!(true)));
        assert_eq!(t, saved("檔名.m4a", &b, crate::tags::read));
    }

    #[test]
    fn broken_files() {
        let tagged = [id3(b"TIT2", "曲"), many(12), ape(&[("Title", "曲"), ("Artist", "甲")]), v1()].concat();
        torture(&[&real(HE), &real(LC), &many(30), &tagged], |src, at| {
            let h = src.at(at, 16).unwrap();
            let _ = (super::is(src, at, &h), super::read(src, at), super::sound(src, at));
        });
    }
}
