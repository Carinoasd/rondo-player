//! Musepack：SV7 的開頭是 `MP+`，SV8 是 `MPCK`。標籤是檔尾的 APEv2。
use super::reader::*;
use super::{adts, Codec, Parsed, Raw, Sound};

const RATES: [u32; 4] = [44100, 48000, 37800, 32000];
/// 一格的取樣數
const FRAME: u64 = 1152;
/// 合成濾波器的延遲（libmpcdec 的 `MPC_DECODER_SYNTH_DELAY`）：解出來的最前面多這麼多個
const DELAY: u64 = 481;
pub(super) const OLD: &str = "這個 Musepack 太舊，解不開";
pub(super) const ODD: &str = "這個 Musepack 的版本解不開";
/// 索引在檔尾，前面寫著它在哪裡；少了一截、找不到索引的，FFmpeg 一格都不給
const CUT: &str = "檔案不完整";

struct Head {
    rate: u32,
    channels: u32,
    /// 真正的長度：每聲道幾個取樣
    samples: u64,
    /// 開頭還要另外丟掉幾個，`mpccut` 剪過的才有；FFmpeg 不會丟
    skip: u64,
    /// 檔案少了後面一截，索引不在了
    cut: bool,
    gain: Raw,
}

/// SV4～SV6 沒有名稱，第一個數字裡是固定的寫法。四個位元組認錯別的檔案的機會不大，但也只在副檔名是新的幾種時才看。
fn old(src: &Src, h: &[u8]) -> bool {
    src.new && matches!(*h, [a, b, c, 0, ..] if a & 0x3f == 1 && (4..=6).contains(&(b >> 3)) && c & 0xdf == 0)
}

pub fn is(src: &mut Src, _at: u64, h: &[u8]) -> R<bool> {
    Ok(h.starts_with(b"MP+") || h.starts_with(b"MPCK") || old(src, h))
}

pub fn read(src: &mut Src, at: u64) -> R<Parsed> {
    let reason = locked(src, at)?;
    let head = if let None | Some(CUT) = reason { Some(head(src, at)?) } else { None };
    let (raw, err) = (adts::words(src, at, true)?, reason.map(str::to_string));
    let Some(h) = head else { return Ok(Parsed { raw, err, ..Default::default() }) };
    let mut p = Parsed { raw, dur: h.samples as f64 / f64::from(h.rate), rate: h.rate.into(), err, ..Default::default() };
    // 標籤寫的可能是後來重新量的，有寫就整組用它，不和檔頭的混在一起
    if !p.raw.keys().any(|k| k.starts_with("rg_") || k.starts_with("r128_")) {
        p.raw.extend(h.gain);
    }
    Ok(p)
}

pub fn sound(src: &mut Src, at: u64) -> R<Sound> {
    let s = Sound { codec: Codec::Musepack, ..Default::default() };
    if locked(src, at)?.is_some() {
        return Ok(s);
    }
    let h = head(src, at)?;
    // FFmpeg 每一格都整格給，最前面固定多 `DELAY` 個，`feed::wave` 會丟掉；這裡給的是丟掉之後該有幾個，曲子才接得起來。
    // SV7 的最後幾個（不到 `DELAY` 個）有時候 FFmpeg 不會給，由轉檔那邊補上無聲。剪過的對不準，不給
    Ok(Sound { rate: h.rate, channels: h.channels, frames: Some(h.samples).filter(|n| *n > 0 && h.skip == 0), ..s })
}

pub fn locked(src: &mut Src, at: u64) -> R<Option<&'static str>> {
    let h = src.at(at, 16)?;
    Ok(match *h {
        [b'M', b'P', b'C', b'K', ..] => match sv8(src, at + 4) {
            Ok(h) => h.cut.then_some(CUT),
            Err(e) if e.starts_with(UNREADABLE) => return Err(e),
            Err(_) => None,
        },
        // 小版本 0 與 1 的 FFmpeg 才解得開
        [b'M', b'P', b'+', v, ..] => match v & 15 {
            // 最後一格寫得比一格還長的，內附的 mpv 會讀出界（CVE-2026-125171）
            7 if v < 0x20 => {
                let h = src.at(at, 28)?;
                (sv7(&h).is_err() || le32(&h, 20)? >> 20 & 0x7ff > FRAME as u32).then_some(CUT)
            }
            ..7 => Some(OLD),
            _ => Some(ODD),
        },
        _ => old(src, &h).then_some(OLD),
    })
}

fn head(src: &mut Src, at: u64) -> R<Head> {
    if src.at(at, 4)? == b"MPCK" { sv8(src, at + 4) } else { sv7(&src.exact(at, 28)?) }
}

fn sv7(h: &[u8]) -> R<Head> {
    let (n, last) = (u64::from(le32(h, 4)?), le32(h, 20)?);
    if h[11] & 0x3f >= 32 {
        return fail("Musepack 檔頭不正確");
    }
    // 最後一格用了幾個取樣；舊的編碼程式沒有寫，只知道不能比解得出來的多
    let extra = match u64::from(last >> 20 & 0x7ff) {
        _ if last >> 31 == 0 => DELAY,
        0 => 0,
        used => FRAME.checked_sub(used).ok_or("Musepack 檔頭不正確")?,
    };
    // 增益是百分之一 dB，峰值以 32768 為滿刻度
    let gain = |i| le16(h, i).map(|v| (v != 0).then(|| f64::from(v as i16) / 100.0));
    let peak = |i| le16(h, i).map(|v| (v != 0).then(|| f64::from(v) / 32768.0));
    let gain = gains([gain(14)?, peak(12)?, gain(18)?, peak(16)?]);
    Ok(Head { rate: RATES[usize::from(h[10] & 3)], channels: 2, samples: (n * FRAME).saturating_sub(extra), skip: 0, cut: false, gain })
}

fn sv8(src: &mut Src, mut at: u64) -> R<Head> {
    let mut found = None;
    // 一包一包：兩個字的名稱、連名稱一起算的長度、內容。聲音前面只有幾包
    for _ in 0..64 {
        let h = src.at(at, 12)?;
        let mut i = 2;
        let Some(size) = varint(&h, &mut i).filter(|n| *n >= i as u64 && h[..2].iter().all(u8::is_ascii_uppercase)) else { break };
        let (body, n) = (at + i as u64, size - i as u64);
        match &h[..2] {
            b"SH" if found.is_none() => found = Some(stream(&src.exact(body, n.min(64))?)?),
            b"RG" => if let (Some(f), Ok(b)) = (&mut found, src.exact(body, 9)) {
                // 增益的算法見 libmpcdec：從 64.82 dB 減，1/256 dB 一格；峰值是 dB，0 dB 是十六位元的 1
                let of = |i| be16(&b, i).map(|v| (v != 0 && b[0] == 1).then(|| f64::from(v) / 256.0));
                let peak = |v: f64| 10f64.powf(v / 20.0) / 32768.0;
                f.gain = gains([of(1)?.map(|v| 64.82 - v), of(3)?.map(peak), of(5)?.map(|v| 64.82 - v), of(7)?.map(peak)]);
            },
            // 索引在這一包之後多遠
            b"SO" => if let (Some(f), Some(far)) = (&mut found, varint(&h, &mut i)) {
                f.cut = at.saturating_add(far) >= src.len;
            },
            b"AP" | b"SE" => break,
            _ => {}
        }
        at = at.saturating_add(size);
    }
    found.ok_or("Musepack 檔頭不正確".into())
}

fn stream(b: &[u8]) -> R<Head> {
    // 前四個位元組是檢查碼；FFmpeg 不檢查，播得出來的就不擋
    if *b.get(4).ok_or("Musepack 檔頭不正確")? != 8 {
        return fail(ODD);
    }
    let mut i = 5;
    let (all, skip) = (varint(b, &mut i), varint(b, &mut i));
    let (Some(all), Some(skip), Some(&[x, y])) = (all, skip, b.get(i..i + 2)) else { return fail("Musepack 檔頭不正確") };
    let rate = *RATES.get(usize::from(x >> 5)).ok_or("Musepack 檔頭不正確")?;
    Ok(Head { rate, channels: u32::from(y >> 4) + 1, samples: all.saturating_sub(skip), skip, cut: false, gain: Raw::new() })
}

/// 每個位元組七個位元，最高位是 1 的後面還有。
fn varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for _ in 0..9 {
        let x = *b.get(*i)?;
        *i += 1;
        v = v << 7 | u64::from(x & 0x7f);
        if x < 0x80 {
            return Some(v);
        }
    }
    None
}

/// 寫成和標籤一樣的文字；沒有量過的是 0，不放。
fn gains([track, track_peak, album, album_peak]: [Option<f64>; 4]) -> Raw {
    let db = |v: f64| format!("{v:.2} dB");
    let peak = |v: f64| format!("{v:.6}");
    [("rg_track", track.map(db)), ("rg_track_peak", track_peak.map(peak)), ("rg_album", album.map(db)), ("rg_album_peak", album_peak.map(peak))]
        .into_iter().filter_map(|(k, v)| Some((k, vec![v?]))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use serde_json::json;

    /// 自己產生的 1,500 個取樣，48 kHz 立體聲，最大聲是 0.5：`mpcenc` 編的 SV8（`mpcgain` 量過），與 `mppenc` 編的 SV7。
    const SV8: &str = "TVBDS1NIDU9f7UgIi1wAMBtSRwwB5wBUTOcAVExFSQeBAR4BU08IilwAAABBUIpU+HbW3KmsapZgACe/+UAAAAAAAAMAQSSRQ0sAkmgAHAHZgJQgAgYyACpwBwW2ASmABTtwEqwByXgGKQAMhyAlcAOS+AtWACugMXABCXwMWgAjAAJK0AAXgBWQAVkAANAAf3/3/5v2f+2b/NQ0rDWZ/xCXjmmMlTBlJJHtWXsKQSeU/kGg63pALVsRK4KdYBII9+eBs2bioJ47I2mk4cXp9/+B+V9j/PnqymYzBmuHTRl8bRv6PyKwhP8B00ejBeeqQSoeyThwgSCwwKVjucRcS2TG9dXifizMb7E+Qzg+9+D62pd9TlcvgA92cbhHBHW7Vsa5C3mO5GmtzDiRUGJUDKc1D65yQ36Pl9Mg0MQgVWDl1pBGsyaC7/vvvfyPuNA+9tb5kgsrLpoiFi40GzAN+DXBYWk6cKnwExdHpIGRJJYaEmZ2cFo7l/g2aSLAMEPhC/1933Xpcn3/x+mw8i7YQRAlQA05u11sYhx0HZ3+fT/n5/5+v+6I+P7eUs7vcAPDT9gkaRP+KUgsqV5ETBm8xrUIqVjilir1YuCNbK0g6dJX+/0/uY7zZ8GwN72wb6ZnS8A1u21Zrv+f3vuW1Y3nGpQnzRfEtwkIEQZXDt3MxRr8rHCI0pVYoLIH60M7UGTQTBjOmfwh8jj7/X+590GiDClwAUWlX+cg+XJh3xyrM8q0LQ9L0T/N6IAiD6ly/F5sZc+wnREe1/fEjRc5VsU6h1sZsEHTwNHVsykKgx7/v8+ddlusyIALZ8f71qdgAvDh9jgO3pvmybbmljf6lwQGY/9lgP2mkVrtfxkA7us+/CSUg0n8A5MiJd37Y+/dH/b6ATvMBvD5fyB8+PmtujUysvL18R+fdr32lC9SDXEKys6/vAcO6y7xRMgNqzvPDrafffZtN3kBdl//M9grFm36v+bNn18oJKH4pPmVu4d+uc//4b9zdLtEOgYiHEfff/dthD5AJlr/Ay3v1f7NWjP+2aW2d6IvJucLA95s7L/AR6QOOmlwYtiv3VQlG9LAOAyZZlXpbJx7Vk9ah95dzv5v1DWzc3X9MBiA+uKjs7QlxjrwtcYJ4NgTcQm1KhQFBJrt6/4oC2awrGQkEBwEpt7SSA7NnKGyv7QowtzQLcSeVastHNxYlEOyj1/1gr3WJtMbpqbxko+XWSXav5Ck+bokszMTtmlYrrFu43Nl/2QCy0GdKnq5DLCu5/WL/8Xt9+0h4nNd8dQl/wlnYcHXhd0a6hAK6Xtl2KokIEImBhAgggggAAEWwEgURQKEQCuwAVgVmACIAGACcCswKAgCgUFwK5ABUAcAFIBWoFAYBwAOgV8BQqAV+ACQCvwKAYBgKDgAoAJKAMACKAQACmAOBQRADAAlMDxikAvhAqEQJnAOZ8OY3dgRQoV0yVQyCcJAjCIIgiCIIgiCIIgiCIIgiNH7Qrz4dHgXqUrq4IArCg4E0Y2IiEcGxqaGhoaGhoaGhoaGhoukEVCTSiGgfo+laqamDKvvWoE6xjGMYxjGBVA4AaBqK9J+E95ijzAySMM8zshZIeLp2v7g5jUfJKf/+/v7+/v7+/v7+x1cGs/+xY//J///+KlVOlmo+qlK1656lr18nWv//8yFh3wa5r/6CEeU31Hbfoz1uOX//+yUnAMQ7gBSs8QjYJW1sCSW+Fr///yI0Pfo54ukkklfgKjBGJ2/4HS+Bt///3OBMA4Kx/+3R4tt39mR3+Fc5znKwitbGVv/kF9fD22222wYINGBUv5HfjIiIjJ/A/+QK/Z//15pn/5nhJJJKnCCXwPeEkkkvB7Ss/JuKjYBwVv/2mqBwVv/wFNUBgESwFNFAw==";
    const SV7: &str = "TVArFwIAAAAAAHFNAAAAAAAAAAAAAMiVD0sBdKLoQuI+M595/6UifJcMcTgcs8YNsc8u/w7567yfQQ5xR+a55P4Z5Z9Z5Z9LZZ9N/p9T9nn0//4/wPmPAeX7+WzNcUsNk5eIUWIq8Il1PVHKBS32PQ4ZWeZx79kGuZP4akJKra/I8cg9R6jA2WgKkfQ/mnagBPD//d8ExH+TZ/Zq3HyscEKNNx6MstAfrJuPjTrTM0MzkSNcFO0YtCQzvVocGf7lFi+75plCl+e//3vhK0H9+4TZzarMQNt9tEG0w8fg8RaupF+yBWzySFpUBpIc0Vn2YMZid8WeWGh62loPuwwuUwD93/8Ov/1Hu5yrHXIn2wMGw12KruHrz6JWKtonA0orHhmQdRQWHOXc0wDa2puODwnswaANt6mH+D/JdAthAAdDiIXSx8l/9YsfIScCnhCMAA3Iv4ACNGDA/NHP4fYeCM97vsRHSNSNvt/q6Kr6da3695+qxiF8At0Gsf58/W03Gyawc30oX4WI4XT34HzlVXX79Sg3tlUlHhidjvffkA7ifQL6Lnrn97cBB8Ep5wN9xx5/319+7cWA+hWYQU76ofrXHobH35EtX239zRn0B/B/ZRrt/DcxIY3SXxn47qC84/wJxC+axIR36WuZWz2FH9X7tpIB+v39i1b0xQNCIuotJka66QkyxuIN7u0SAv4hZR7SAfn5Kd7y/f39FijOBfIB1hH26blgHQIGEh4K+r1BUtYdBhLqzc39CQrjD/j7CxTxwjjDz9YoBAKHlUCfLw54FAL2hEIgJI8HZN7ABUQD4XuM5fLhT7Xw/3XtvHv/cncHQ6M7LlsAFdDgjNScjE2NXN1yNwDg2q1A63tjUagdcMS6T7YNctswDXtt27Ytk23LpgX2s222RVuw25Ipy3sHoEzwUiqZ/2lBgJIkaYInzkxJOWVOnr44fw5/Jjlt+9njn/Pss8pXBs8f/rjnnpnknnvnkXnufQzEmTZaBKznHHEiopFc56Up2zVComJjIiIiIiIiIiIiIiIiy++0JkP9AxmzcUk63CI7KKiyNsXmJmeopqamxqampqampqamHmdgpmfjh/FSTXen4268DBEREf07YBMRKmU35KjLkCIJb9gbvsC6ke4hAn4C3vsFAgICAgICAgL9/gMCP5X+//n///GzLMq0zHKy7W3b+rZ7hNu2qtMYCqqqqorV1dmvN39VVQ1V1X8kv6rR/Kf0/+XX/4MAAABw";

    fn real(s: &str) -> Vec<u8> {
        base64::engine::general_purpose::STANDARD.decode(s).unwrap()
    }

    fn ape(list: &[(&str, impl AsRef<[u8]>)]) -> Vec<u8> {
        let b: Vec<u8> = list.iter().flat_map(|(k, v)| [&(v.as_ref().len() as u32).to_le_bytes()[..], &[0; 4], k.as_bytes(), &[0], v.as_ref()].concat()).collect();
        [&b[..], b"APETAGEX", &2000u32.to_le_bytes(), &(b.len() as u32 + 32).to_le_bytes(), &(list.len() as u32).to_le_bytes(), &[0; 12]].concat()
    }

    fn saved<T>(b: &[u8], f: impl Fn(&std::path::Path) -> T) -> T {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("檔名.mpc");
        std::fs::write(&p, b).unwrap();
        f(&p)
    }

    /// 改掉 SV8 的 RG：四個數字依序是單曲的增益與峰值、專輯的增益與峰值。
    fn gained(v: [u16; 4]) -> Vec<u8> {
        let mut b = real(SV8);
        let at = b.windows(2).position(|w| w == b"RG").unwrap() + 4;
        v.iter().enumerate().for_each(|(i, x)| b[at + i * 2..at + i * 2 + 2].copy_from_slice(&x.to_be_bytes()));
        b
    }

    #[test]
    fn length_and_rate() {
        for data in [SV7, SV8] {
            let b = real(data);
            for b in [b.clone(), [&b"ID3\x04\0\0\0\0\0\x0f"[..], b"TIT2\0\0\0\x05\0\0\x03AB\0\0", &b].concat()] {
                let t = saved(&b, crate::tags::read);
                assert_eq!((&t["ok"], &t["rate"], &t["bits"], &t["dur"]), (&json!(true), &json!(48000), &json!(0), &json!(0.03)));
                assert_eq!((saved(&b, crate::tags::gains).seconds * 48000.0).round(), 1500.0);
                assert_eq!(saved(&b, |p| crate::tags::sound(p).unwrap()), Sound { codec: Codec::Musepack, rate: 48000, channels: 2, frames: Some(1500), ..Default::default() });
                assert_eq!(saved(&b, crate::tags::locked), None);
            }
        }
        // 沒有寫最後一格用了多少的舊檔案，扣掉開頭的延遲；檔頭各種取樣率
        let mut b = real(SV7);
        b[20..24].fill(0);
        for (i, rate) in RATES.into_iter().enumerate() {
            b[10] = b[10] & 0xfc | i as u8;
            let p = read(&mut Src::memory(b.clone()), 0).unwrap();
            assert_eq!((p.rate, (p.dur * f64::from(rate)).round()), (rate.into(), 2304.0 - 481.0));
        }
        // 剪過的：開頭要丟掉的不算在長度裡，取樣數也對不準
        let mut b = real(SV8);
        let at = b.windows(3).position(|w| w == [0x8b, 0x5c, 0]).unwrap();
        b[at + 2] = 100;
        assert_eq!((saved(&b, crate::tags::gains).seconds * 48000.0).round(), 1400.0);
        assert_eq!(saved(&b, |p| crate::tags::sound(p).unwrap()).frames, None);
        let h = stream(&[0, 0, 0, 0, 8, 0x8b, 0x5c, 0x74, 0x1b, 0x18]).unwrap();
        assert_eq!((h.rate, h.channels, h.samples, h.skip), (44100, 2, 1500 - 116, 116));
    }

    /// 後面少了一截的 SV8 完全沒有聲音，不能說成能播；歌名與長度照樣看得到。SV7 沒有索引，放得到斷掉的地方。
    #[test]
    fn missing_ends() {
        let b = real(SV8);
        let table = b.windows(2).rposition(|w| w == b"ST").unwrap();
        for (n, why) in [(b.len(), None), (table + 1, None), (table, Some(CUT)), (b.len() / 2, Some(CUT))] {
            let t = saved(&b[..n], crate::tags::read);
            assert_eq!((t["err"].as_str(), &t["ok"], &t["dur"], &t["rate"]), (why, &json!(why.is_none()), &json!(0.03), &json!(48000)), "{n}");
            assert_eq!((saved(&b[..n], crate::tags::locked), saved(&b[..n], crate::tags::opened)), (why, why.map_or(Ok(0), Err)), "{n}");
        }
        let mut b = real(SV7);
        assert_eq!(saved(&b[..b.len() / 2], crate::tags::locked), None);
        // 最後一格比一格還長、檔頭只有一半的 SV7：不交給 mpv
        for (last, why) in [(0xc800_0000u32, None), (0xc810_0000, Some(CUT)), (0x7ff0_0000, Some(CUT)), (0, None)] {
            b[20..24].copy_from_slice(&last.to_le_bytes());
            assert_eq!(saved(&b, crate::tags::locked), why, "{last:x}");
        }
        assert_eq!(saved(&b[..20], crate::tags::locked), Some(CUT));
    }

    /// 檔頭裡的音量。數字與 `mpcdec -i` 顯示的相同：增益 70.78 dB（標籤的寫法是 -5.96 dB）。
    #[test]
    fn gain_in_the_header() {
        let g = saved(&gained([0x46c8, 0x5a41, 0x4000, 0]), crate::tags::gains);
        assert_eq!((g.track, g.album, g.album_peak), (Some(-5.96), Some(0.82), None));
        assert!((g.track_peak.unwrap() - 0.9937).abs() < 1e-4);
        // `mpcgain` 對這個檔案量到的峰值；太短，增益沒有量出來
        let g = saved(&real(SV8), crate::tags::gains);
        assert!(g.track.is_none() && (g.track_peak.unwrap() - 0.5).abs() < 0.001, "{g:?}");
        // SV7 是百分之一 dB、直接寫的峰值
        let mut b = real(SV7);
        b[12..20].copy_from_slice(&[0x00, 0x40, 0x12, 0xfd, 0xff, 0x7f, 0x90, 0x01]);
        let g = saved(&b, crate::tags::gains);
        assert_eq!((g.track, g.track_peak, g.album, g.album_peak), (Some(-7.5), Some(0.5), Some(4.0), Some(0.999969)));
        assert_eq!(saved(&gained([0; 4]), crate::tags::gains).track, None);
        // 標籤有寫就整組用標籤的
        let g = saved(&[gained([0x46c8, 0x5a41, 0x46c8, 0x5a41]), ape(&[("REPLAYGAIN_TRACK_GAIN", "+1.00 dB")])].concat(), crate::tags::gains);
        assert_eq!((g.track, g.track_peak, g.album), (Some(1.0), None, None));
    }

    #[test]
    fn tags_and_old_versions() {
        let tag = ape(&[("Title", "曲"), ("Artist", "甲\0乙"), ("Cuesheet", "FILE")]);
        let id3 = b"ID3\x04\0\0\0\0\0\x0dTIT2\0\0\0\x03\0\0\x03AB";
        for data in [SV7, SV8] {
            let b = [&id3[..], &real(data), &tag].concat();
            let t = saved(&b, crate::tags::read);
            assert_eq!((&t["title"], &t["artist"], &t["ok"]), (&json!("曲"), &json!(["甲", "乙"]), &json!(true)));
            assert_eq!(saved(&b, crate::tags::sheet).as_deref(), Some("FILE"));
        }
        // SV4、SV5、SV6 沒有名稱；`MP+` 的版本不是 7 的 FFmpeg 也不收
        for (head, why) in [([0xc1, 0x27, 0x20, 0], OLD), ([0xc1, 0x2f, 0x20, 0], OLD), ([0x41, 0x37, 0, 0], OLD), (*b"MP+\x06", OLD), (*b"MP+\x27", ODD), (*b"MP+\x08", ODD)] {
            let b = [&head[..], &[1; 200], &tag].concat();
            let t = saved(&b, crate::tags::read);
            assert_eq!((&t["title"], &t["ok"], &t["err"]), (&json!("曲"), &json!(false), &json!(why)), "{head:?}");
            assert_eq!(saved(&b, crate::tags::locked), Some(why));
        }
        assert_eq!(saved(&[0xc1, 0x27, 0x21, 0, 1, 1, 1, 1], crate::tags::locked), Some("不支援這種檔案"), "看不懂的");
    }

    /// 第一版的 APE 標籤沒有規定編碼，早期的中日文寫的是系統的編碼，整個標籤一起看。第二版一定是 UTF-8，寫壞的照舊不收。
    #[test]
    fn early_tags_in_local_encodings() {
        for (e, title, artist) in [(encoding_rs::BIG5, "夜空下的約定", "陳小明與月光合唱團"), (encoding_rs::SHIFT_JIS, "ガラスの靴をはいて", "ゆきこと少年少女合唱団")] {
            let mut tag = ape(&[("Title", e.encode(title).0), ("Artist", e.encode(artist).0), ("Album", "Plain".as_bytes().into())]);
            let at = tag.len() - 24;
            for (version, want) in [(1000u32, Some(title)), (2000, None)] {
                tag[at..at + 4].copy_from_slice(&version.to_le_bytes());
                let b = [real(SV7), tag.clone()].concat();
                let t = saved(&b, crate::tags::read);
                assert_eq!((t["title"].as_str().filter(|t| *t != "檔名"), &t["artist"], &t["album"]), (want, &if want.is_some() { json!([artist]) } else { json!(null) }, &json!("Plain")), "{version}");
            }
        }
    }

    #[test]
    fn broken_files() {
        let tagged = [real(SV8), ape(&[("Title", "曲"), ("Artist", "甲")])].concat();
        let head = |s: &str| real(s)[..80].to_vec();
        adts::torture(&[&real(SV8), &real(SV7), &tagged, &head(SV8), &head(SV7)], |src, at| {
            let h = src.at(at, 16).unwrap();
            let _ = (is(src, at, &h), read(src, at), sound(src, at), locked(src, at));
        });
    }
}
