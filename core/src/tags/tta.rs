//! TTA（True Audio）。標籤是檔頭的 ID3v2、檔尾的 APEv2 或 ID3v1。
use super::reader::*;
use super::{tak, Codec, Parsed, Sound};

pub fn is(_src: &mut Src, _at: u64, h: &[u8]) -> R<bool> {
    Ok(h.starts_with(b"TTA1") || h.starts_with(b"TTA2"))
}

/// `TTA1` 的檔頭，一共 22 個位元組。
struct Head {
    /// 1 是一般的，2 是要密碼的，3 是浮點的
    kind: u16,
    channels: u32,
    bits: u32,
    rate: u32,
    n: u32,
    sum: bool,
}

/// `TTA2` 的檔頭沒有公開的說明，是 None。
fn head(src: &mut Src, at: u64) -> R<Option<Head>> {
    let h = src.exact(at, 4)?;
    if h != b"TTA1" {
        return Ok(None);
    }
    let h = src.exact(at, 22)?;
    let mut crc = flate2::Crc::new();
    crc.update(&h[..18]);
    let h = Head { kind: le16(&h, 4)?, channels: le16(&h, 6)?.into(), bits: le16(&h, 8)?.into(), rate: le32(&h, 10)?, n: le32(&h, 14)?, sum: crc.sum() == le32(&h, 18)? };
    if h.rate == 0 || h.channels == 0 { fail("TTA 檔頭不正確") } else { Ok(Some(h)) }
}

pub(super) const TWO: &str = "這個 TTA 是第二版（TTA2），解不開";
pub(super) const SECRET: &str = "這個 TTA 有密碼保護，不能播放";
pub(super) const FLOAT: &str = "這個 TTA 是浮點的，解不開";
pub(super) const WIDE: &str = "這個 TTA 是 32 位元的，解不開";
pub(super) const RARE: &str = "這個 TTA 的壓縮方法太少見，解不開";

/// FFmpeg 的 `tta.c` 解得開的只有 24 位元以內的整數。
fn reason(h: &Option<Head>) -> Option<&'static str> {
    match h {
        None => Some(TWO),
        Some(h) => match h.kind {
            1 if (1..=24).contains(&h.bits) && h.channels <= 16 => None,
            2 => Some(SECRET),
            3 => Some(FLOAT),
            1 if h.bits > 24 => Some(WIDE),
            _ => Some(RARE),
        },
    }
}

pub fn read(src: &mut Src, at: u64) -> R<Parsed> {
    let h = head(src, at)?;
    // 和 MP3 一樣以 ID3v2 為準；作者的格式說明也是把 ID3v2 放在最前面
    let raw = tak::tags(src, false)?;
    let err = reason(&h).map(Into::into);
    Ok(match h {
        Some(h) => Parsed { raw, dur: f64::from(h.n) / f64::from(h.rate), rate: h.rate.into(), bits: h.bits.into(), err },
        None => Parsed { raw, err, ..Default::default() },
    })
}

pub fn sound(src: &mut Src, at: u64) -> R<Sound> {
    let Some(h) = head(src, at)? else { return Ok(Sound { codec: Codec::Tta, ..Default::default() }) };
    let frames = (h.sum && h.n > 0 && whole(src, at + 22, &h)?).then_some(h.n.into());
    Ok(Sound { codec: Codec::Tta, rate: h.rate, bits: h.bits, channels: h.channels, frames, float: h.kind == 3, ..Default::default() })
}

pub fn locked(src: &mut Src, at: u64) -> R<Option<&'static str>> {
    Ok(reason(&head(src, at)?))
}

/// 檔頭後面是每一格的長度，四個位元組一個，最後是檢查碼：加起來比檔案長的，後面少了一截。
fn whole(src: &mut Src, at: u64, h: &Head) -> R<bool> {
    // 一格約 1.04 秒
    let per = (u64::from(h.rate) * 256 / 245).max(1);
    let table = u64::from(h.n).div_ceil(per) * 4;
    // 沒有這麼長的錄音，是檔頭寫錯
    if table > 4 << 20 || at + table > src.len {
        return Ok(false);
    }
    let sizes: u64 = src.exact(at, table)?.as_chunks().0.iter().map(|b| u64::from(u32::from_le_bytes(*b))).sum();
    Ok(at + table + 4 + sizes <= src.len)
}

#[cfg(test)]
mod tests {
    use super::super::tak::tests::{ape, id3v1, id3v2, saved};
    use super::*;
    use crate::tags;
    use serde_json::json;

    fn head(magic: &[u8], kind: u16, channels: u16, bits: u16, rate: u32, n: u32) -> Vec<u8> {
        let b = [magic, &kind.to_le_bytes(), &channels.to_le_bytes(), &bits.to_le_bytes(), &rate.to_le_bytes(), &n.to_le_bytes()].concat();
        let mut crc = flate2::Crc::new();
        crc.update(&b);
        [&b[..], &crc.sum().to_le_bytes()].concat()
    }

    /// 每一格都是 100 個位元組的零；只看檔頭，不會真的解開。
    fn made(kind: u16, channels: u16, bits: u16, rate: u32, n: u32) -> Vec<u8> {
        let count = (n as usize).div_ceil((u64::from(rate) * 256 / 245) as usize);
        [head(b"TTA1", kind, channels, bits, rate, n), 100u32.to_le_bytes().repeat(count), vec![0; 4 + 100 * count]].concat()
    }

    #[test]
    fn headers() {
        for (channels, bits, rate, n) in [(2, 16, 44100, 46080), (2, 16, 44100, 46081), (1, 8, 8000, 1), (6, 24, 192_000, 1_000_000), (2, 20, 48000, 48000)] {
            let data = made(1, channels, bits, rate, n);
            saved("a.tta", &data, |p| {
                let t = tags::read(p);
                assert_eq!((&t["ok"], &t["rate"], &t["bits"], &t["dur"]), (&json!(true), &json!(rate), &json!(bits), &json!(crate::text::round2(f64::from(n) / f64::from(rate)))));
                assert_eq!(tags::sound(p).unwrap(), Sound { codec: Codec::Tta, rate, bits: bits.into(), channels: channels.into(), frames: Some(n.into()), ..Default::default() });
                assert_eq!(tags::locked(p), None);
            });
            // 後面少了一截、檔頭壞了的，取樣數不能當真
            let mut bad = data.clone();
            bad[18] ^= 1;
            for d in [&data[..data.len() - 1], &bad] {
                let s = saved("a.tta", d, |p| tags::sound(p).unwrap());
                assert_eq!((s.rate, s.frames), (rate, None));
            }
        }
    }

    /// 解不開的要說為什麼，歌名照樣看得到。
    #[test]
    fn ones_that_cannot_play() {
        for (kind, channels, bits, says) in [(2, 2, 16, "密碼"), (3, 2, 32, "浮點"), (1, 2, 32, "32 位元"), (1, 2, 0, "少見"), (1, 17, 16, "少見"), (4, 2, 16, "少見"), (0, 2, 16, "少見")] {
            saved("a.tta", &[made(kind, channels, bits, 44100, 1000), ape(&[("Title", "歌名".as_bytes())])].concat(), |p| {
                let (why, t) = (tags::locked(p), tags::read(p));
                assert!(why.is_some_and(|w| w.contains(says)), "{kind} {channels} {bits} {why:?}");
                assert_eq!((&t["ok"], t["err"].as_str(), &t["title"]), (&json!(false), why, &json!("歌名")));
                assert_eq!(tags::sound(p).unwrap().float, kind == 3);
            });
        }
        saved("a.tta", &[&id3v2(&[("TIT2", "歌名")])[..], b"TTA2", &[0; 100]].concat(), |p| {
            assert!(tags::locked(p).is_some_and(|w| w.contains("TTA2")) && tags::read(p)["title"] == "歌名" && tags::sound(p).unwrap().codec == Codec::Tta);
        });
        for bad in [&head(b"TTA1", 1, 2, 16, 0, 9)[..], &head(b"TTA1", 1, 0, 16, 44100, 9), b"TTA1", &head(b"TTA1", 1, 2, 16, 1, u32::MAX)] {
            assert_eq!(saved("a.tta", bad, |p| tags::sound(p).unwrap().frames), None);
        }
    }

    /// 三種標籤都有時：先看 ID3v2，沒有的欄位看 APE，最後才是會切斷的 ID3v1。
    #[test]
    fn many_tags() {
        let (two, one) = (id3v2(&[("TIT2", "前面"), ("TPUB", "廠牌")]), id3v1("Old", "Old Album"));
        let ape = ape(&[("Title", "歌名".as_bytes()), ("Album", "專輯".as_bytes()), ("Cuesheet", b"FILE"), ("Cover Art (Front)", b"a.jpg\0\xff\xd8\xff\xe0")]);
        let sound = made(1, 2, 16, 44100, 1000);
        for (data, title, album, cue) in [
            ([&two[..], &sound, &ape, &one].concat(), "前面", Some("專輯"), Some("FILE")),
            ([&sound[..], &ape, &one].concat(), "歌名", Some("專輯"), Some("FILE")),
            ([&two[..], &sound, &one].concat(), "前面", Some("Old Album"), None),
            ([&two[..], &sound].concat(), "前面", None, None),
            ([&sound[..], &one].concat(), "Old", Some("Old Album"), None),
        ] {
            saved("a.tta", &data, |p| {
                let t = tags::read(p);
                assert_eq!((t["title"].as_str(), t["album"].as_str(), tags::sheet(p).as_deref()), (Some(title), album, cue));
                assert_eq!((tags::picture(p).is_some(), tags::sound(p).unwrap().frames), (cue.is_some(), Some(1000)));
            });
        }
    }
}
