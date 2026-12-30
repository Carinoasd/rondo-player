//! 音檔裡的聲音是什麼：只看內容，副檔名寫什麼不算數。
//! 送給播放機時，用來決定能不能原樣送，以及轉成 WAV 時剛好有幾個取樣。
use super::reader::*;
use super::{chunks, id3, mp3, mp4, other, vorbis};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Codec {
    Flac,
    Wav,
    Aiff,
    Alac,
    Mp3,
    Dsf,
    Dff,
    Ape,
    WavPack,
    Aac,
    Vorbis,
    Opus,
    Tak,
    Tta,
    Musepack,
    /// 有損的 WMA：標準、Pro、語音
    Wma,
    WmaLossless,
    /// 外殼是 Matroska，裡面是有損的
    Mka,
    /// 外殼是 Matroska，裡面是 FLAC、PCM 這些
    MkaLossless,
    Sacd,
    #[default]
    Other,
}

/// 認不出來、沒有寫的是 0。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Sound {
    pub codec: Codec,
    pub rate: u32,
    pub bits: u32,
    pub channels: u32,
    /// 每個聲道有幾個取樣；只有檔頭寫得準的才有
    pub frames: Option<u64>,
    pub float: bool,
    /// 外殼是 WAV、AIFF、DFF，裡面卻另外壓縮過（ADPCM、DST…）
    pub packed: bool,
    /// 低位元組在前的 AIFF：不認得的播放機照平常的順序播，會是很大聲的雜音
    pub swapped: bool,
    /// 一個位元的 DSD
    pub dsd: bool,
}

/// 檔案讀不到時才是 Err；看不懂的是 `Codec::Other`。
pub(crate) fn sound(path: &Path) -> R<Sound> {
    if crate::sacd::is_iso(&path.to_string_lossy()) {
        let frames = match crate::sacd::serve::disc(path) {
            Ok(d) => d.frames as u64 * 37632,
            Err(crate::sacd::Stop::Read(e)) => return Err(format!("{UNREADABLE}{e}")),
            Err(_) => 0,
        };
        return Ok(Sound { codec: Codec::Sacd, rate: crate::sacd::RATE as u32, bits: 1, channels: 2, frames: (frames > 0).then_some(frames), packed: true, dsd: true, ..Default::default() });
    }
    let mut src = Src::open(path).map_err(unread)?;
    look(&mut src).or_else(|e| if e.starts_with(UNREADABLE) { Err(e) } else { Ok(Sound::default()) })
}

fn look(src: &mut Src) -> R<Sound> {
    let h = src.at(0, 16)?;
    let named = |at: usize, name: &[u8]| h.get(at..at + name.len()) == Some(name);
    match () {
        _ if named(0, b"RIFF") && named(8, b"WAVE") => wav(src),
        _ if named(0, b"FORM") && named(8, b"AIF") => aiff(src),
        _ if named(0, b"FRM8") && named(12, b"DSD ") => dff(src),
        _ if named(0, b"DSD ") => dsf(src),
        _ if named(0, b"MAC ") => ape(src),
        _ if named(0, b"wvpk") => wavpack(src),
        _ if named(0, b"OggS") => ogg(src),
        _ if named(4, b"ftyp") => m4a(src),
        _ => match if src.new { super::fresh(src)? } else { None } {
            Some((k, at)) => (k.sound)(src, at),
            None => after_tags(src),
        },
    }
}

/// FLAC 與 MP3 前面可能有 ID3，而且可能疊好幾個。
fn after_tags(src: &mut Src) -> R<Sound> {
    let mut at = 0;
    for _ in 0..16 {
        let h = src.at(at, 10)?;
        if !h.starts_with(b"ID3") || h.len() < 10 {
            break;
        }
        at += 10 + u64::from(id3::padded(&h[6..]));
    }
    let h = src.at(at, 4)?;
    if h == b"fLaC" {
        // 第一塊一定是 STREAMINFO
        let b = src.exact(at + 4, 38)?;
        return if b[0] & 0x7f == 0 { flac(&b[4..]) } else { fail("沒有 STREAMINFO") };
    }
    if at > 0 || h.len() == 4 && h[0] == 0xff && h[1] & 0xe6 == 0xe2 {
        if let Some((rate, channels)) = mp3::head(src, at)? {
            return Ok(Sound { codec: Codec::Mp3, rate, channels, ..Default::default() });
        }
    }
    Ok(Sound::default())
}

fn flac(info: &[u8]) -> R<Sound> {
    let (rate, bits, n) = vorbis::stream_info(info)?;
    Ok(Sound { codec: Codec::Flac, rate: rate as u32, bits: bits as u32, channels: u32::from(info[12] >> 1 & 7) + 1, frames: (n > 0).then_some(n), ..Default::default() })
}

fn wav(src: &mut Src) -> R<Sound> {
    let root = chunks::RIFF.root(src)?;
    let all = chunks::RIFF.children(src, &root, 4)?;
    let (fmt, data) = (chunks::find(&all, "fmt")?, chunks::find(&all, "data")?);
    let f = src.at(fmt.at, fmt.size.min(40))?;
    let (mut tag, align) = (le16(&f, 0)?, u64::from(le16(&f, 12)?));
    if tag == 0xfffe {
        tag = le16(&f, 24)?;
    }
    // 邊錄邊寫的檔案，長度可能是 0 或最大值
    let left = src.len.saturating_sub(data.at);
    let size = if data.size == 0 { left } else { data.size.min(left) };
    let packed = !matches!(tag, 1 | 3);
    Ok(Sound {
        codec: Codec::Wav, rate: le32(&f, 4)?, bits: u32::from(le16(&f, 14)?), channels: u32::from(le16(&f, 2)?),
        frames: (!packed && align > 0).then(|| size / align), float: tag == 3, packed, ..Default::default()
    })
}

fn aiff(src: &mut Src) -> R<Sound> {
    let p = chunks::aiff(src).or_else(|e| if e.starts_with(UNREADABLE) { Err(e) } else { Ok(Default::default()) })?;
    let root = chunks::FORM.root(src)?;
    let all = chunks::FORM.children(src, &root, 4)?;
    let comm = chunks::find(&all, "COMM")?;
    let c = src.at(comm.at, comm.size.min(22))?;
    let how = if root.name == "AIFC" { c.get(18..22).unwrap_or_default().to_ascii_lowercase() } else { b"none".to_vec() };
    let (channels, bits) = (u32::from(be16(&c, 0)?), u32::from(be16(&c, 6)?));
    let float = matches!(&how[..], b"fl32" | b"fl64");
    let packed = !float && !matches!(&how[..], b"none" | b"sowt" | b"twos");
    Ok(Sound { codec: Codec::Aiff, rate: p.rate as u32, bits, channels, frames: (!packed).then_some(u64::from(be32(&c, 2)?)), float, packed, swapped: how == b"sowt", ..Default::default() })
}

fn dsf(src: &mut Src) -> R<Sound> {
    let h = src.exact(0, 92)?;
    let ok = &h[28..32] == b"fmt " && le32(&h, 40)? == 1 && le32(&h, 44)? == 0 && &h[80..84] == b"data";
    let (channels, rate, n) = (le32(&h, 52)?, le32(&h, 56)?, le64(&h, 64)?);
    if !ok || rate == 0 {
        return fail("DSF 檔頭不正確");
    }
    Ok(Sound { codec: Codec::Dsf, rate, bits: 1, channels, frames: Some(n), dsd: true, ..Default::default() })
}

fn dff(src: &mut Src) -> R<Sound> {
    let root = chunks::FRM8.root(src)?;
    let all = chunks::FRM8.children(src, &root, 4)?;
    let prop = chunks::find(&all, "PROP")?.clone();
    let mut s = Sound { codec: Codec::Dff, bits: 1, dsd: true, packed: true, ..Default::default() };
    for c in chunks::FRM8.children(src, &prop, 4)? {
        match c.id.as_str() {
            "FS" => s.rate = be32(&src.exact(c.at, 4)?, 0)?,
            "CHNL" => s.channels = u32::from(be16(&src.exact(c.at, 2)?, 0)?),
            "CMPR" => s.packed = src.exact(c.at, 4)? != b"DSD ",
            _ => {}
        }
    }
    if !s.packed && s.channels > 0 {
        s.frames = Some(chunks::find(&all, "DSD")?.size / u64::from(s.channels) * 8);
    }
    Ok(s)
}

fn m4a(src: &mut Src) -> R<Sound> {
    let (d, dur) = mp4::track(src)?;
    let (kind, e) = (d.get(..4).ok_or("stsd 不完整")?, d.get(4..).unwrap_or_default());
    // 外層的欄位有些檔案固定寫 44100、16 位元，ALAC 以自己的那一段為準
    let mut s = Sound { rate: be32(e, 24)? >> 16, channels: u32::from(be16(e, 16)?), ..Default::default() };
    if kind == b"mp4a" {
        s.codec = Codec::Aac;
    } else if kind == b"alac" && e.get(32..36) == Some(b"alac") {
        let b = e.get(40..64).ok_or("alac 不完整")?;
        (s.codec, s.bits, s.channels, s.rate) = (Codec::Alac, u32::from(b[5]), u32::from(b[9]), be32(b, 20)?);
        s.frames = Some((dur * f64::from(s.rate)).round() as u64).filter(|n| *n > 0);
    }
    Ok(s)
}

/// 格數自己算：`other::ape` 的長度照舊版的算法，3.8 的「特高」壓縮會少算。
fn ape(src: &mut Src) -> R<Sound> {
    let h = src.exact(0, 76)?;
    let version = le16(&h, 4)?;
    let (channels, rate, bits, per, last, frames);
    if version >= 3980 {
        (per, last, frames) = (le32(&h, 56)?, le32(&h, 60)?, le32(&h, 64)?);
        (bits, channels, rate) = (u32::from(le16(&h, 68)?), le16(&h, 70)?, le32(&h, 72)?);
    } else {
        let (level, flags) = (le16(&h, 6)?, le16(&h, 8)?);
        (channels, rate, frames, last) = (le16(&h, 10)?, le32(&h, 12)?, le32(&h, 24)?, le32(&h, 28)?);
        bits = if flags & 1 != 0 { 8 } else if flags & 8 != 0 { 24 } else { 16 };
        per = if version >= 3950 { 73728 * 4 } else if version >= 3900 || version >= 3800 && level >= 4000 { 73728 } else { 9216 };
    }
    let n = if frames > 0 { u64::from(frames - 1) * u64::from(per) + u64::from(last) } else { 0 };
    Ok(Sound { codec: Codec::Ape, rate, bits, channels: channels.into(), frames: (n > 0).then_some(n), ..Default::default() })
}

fn wavpack(src: &mut Src) -> R<Sound> {
    let flags = le32(&src.exact(0, 32)?, 24)?;
    let p = other::wavpack(src)?;
    // 超過兩個聲道時，每一塊只裝其中兩個
    let channels = if flags & 0x1800 != 0x1800 { 8 } else if flags & 4 != 0 { 1 } else { 2 };
    let dsd = flags >> 31 == 1;
    let n = (p.dur * p.rate as f64).round() as u64;
    Ok(Sound { codec: Codec::WavPack, rate: p.rate as u32, bits: p.bits as u32, channels, frames: (n > 0 && !dsd).then_some(n), float: flags & 0x80 != 0, dsd, ..Default::default() })
}

/// 長度要讀到最後一頁才知道，而且不一定準，所以都不給。
fn ogg(src: &mut Src) -> R<Sound> {
    let page = vorbis::page(src, 0)?;
    let b = page.packets.first().ok_or("Ogg 是空的")?;
    Ok(if b.starts_with(b"\x01vorbis") {
        Sound { codec: Codec::Vorbis, rate: le32(b, 12)?, channels: u32::from(*b.get(11).unwrap_or(&0)), ..Default::default() }
    } else if b.starts_with(b"OpusHead") {
        Sound { codec: Codec::Opus, rate: 48000, channels: u32::from(*b.get(9).unwrap_or(&0)), ..Default::default() }
    } else if b.starts_with(b"\x7fFLAC") {
        // 內容是 FLAC，但外殼不是，不能當成 FLAC 送
        Sound { codec: Codec::Other, frames: None, ..flac(b.get(17..).unwrap_or_default())? }
    } else {
        Sound::default()
    })
}
