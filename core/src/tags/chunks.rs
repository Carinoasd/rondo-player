//! 以區塊組成的格式：WAV、AIFF、DFF、DSF。
use super::reader::*;
use super::{id3, Parsed, Raw};

/// 區塊數量上限；正常檔案只有十幾個，避免做壞的檔案拖住掃描。
const MAX_CHUNKS: usize = 10_000;

pub(super) struct Kind {
    header: u64,
    little: bool,
    lists: &'static [&'static str],
}

pub(super) const RIFF: Kind = Kind { header: 8, little: true, lists: &["RIFF", "LIST"] };
pub(super) const FORM: Kind = Kind { header: 8, little: false, lists: &["FORM"] };
pub(super) const FRM8: Kind = Kind { header: 12, little: false, lists: &["FRM8", "PROP"] };

#[derive(Clone, Debug)]
pub(super) struct Chunk {
    pub id: String,
    /// 內容開始的位置與檔案自報的長度
    pub at: u64,
    pub size: u64,
    /// 容器的名稱
    pub name: String,
}

impl Kind {
    /// 讀一個區塊的標頭。不合法時回傳 None，代表後面不用再找。
    fn chunk(&self, src: &mut Src, off: u64) -> R<Option<Chunk>> {
        let h = src.at(off, self.header)?;
        if (h.len() as u64) < self.header {
            return Ok(None);
        }
        let size = match (self.header, self.little) {
            (12, _) => be64(&h, 4)?,
            (_, true) => le32(&h, 4)? as u64,
            _ => be32(&h, 4)? as u64,
        };
        let id = String::from_utf8_lossy(&h[..4]).trim_ascii_end().to_string();
        if id.is_empty() || !id.bytes().all(|b| (b' '..=b'~').contains(&b)) {
            return Ok(None);
        }
        let mut c = Chunk { id, at: off + self.header, size, name: String::new() };
        if self.lists.contains(&c.id.as_str()) {
            if size < 4 {
                return Ok(None);
            }
            let name = src.at(c.at, 4)?;
            if !name.is_ascii() {
                return fail("區塊名稱不正確");
            }
            c.name = String::from_utf8_lossy(&name).into_owned();
        }
        Ok(Some(c))
    }

    pub fn root(&self, src: &mut Src) -> R<Chunk> {
        match self.chunk(src, 0)? {
            Some(c) if c.id == self.lists[0] => Ok(c),
            _ => fail("檔頭不正確"),
        }
    }

    pub fn children(&self, src: &mut Src, parent: &Chunk, skip: u64) -> R<Vec<Chunk>> {
        let end = parent.at.saturating_add(parent.size).saturating_add(parent.size & 1);
        let (mut at, mut out) = (parent.at + skip, Vec::new());
        while at < end && out.len() < MAX_CHUNKS {
            let Some(c) = self.chunk(src, at)? else { break };
            at = c.at.saturating_add(c.size).saturating_add(c.size & 1);
            out.push(c);
        }
        Ok(out)
    }
}

pub(super) fn find<'a>(chunks: &'a [Chunk], id: &str) -> R<&'a Chunk> {
    chunks.iter().find(|c| c.id == id).ok_or_else(|| format!("沒有 {id} 區塊"))
}

fn tagged(src: &mut Src, at: Option<u64>, mut p: Parsed) -> R<Parsed> {
    if let Some(at) = at {
        if let Some(t) = id3::read(src, at)? {
            p.raw = t.raw();
        }
    }
    Ok(p)
}

/// 只讀 `id3` 區塊；LIST/INFO 常有亂碼，不讀。
pub fn wav(src: &mut Src) -> R<Parsed> {
    let root = RIFF.root(src)?;
    let all = RIFF.children(src, &root, 4)?;
    let fmt = find(&all, "fmt")?;
    let f = src.at(fmt.at, fmt.size.min(16))?;
    let (rate, align, bits) = (le32(&f, 4)?, le16(&f, 12)?, le16(&f, 14)?);
    let mut p = Parsed { rate: rate as i64, bits: bits as i64, ..Default::default() };
    if let (Ok(data), true) = (find(&all, "data"), align > 0 && rate > 0) {
        p.dur = data.size as f64 / align as f64 / rate as f64;
    }
    tagged(src, find(&all, "id3").ok().map(|c| c.at), p)
}

pub fn aiff(src: &mut Src) -> R<Parsed> {
    let root = FORM.root(src)?;
    let all = FORM.children(src, &root, 4)?;
    let comm = find(&all, "COMM")?;
    let c = src.at(comm.at, comm.size.min(18))?;
    let (frames, bits) = (be32(&c, 2)?, be16(&c, 6)?);
    let (exp, mantissa) = (be16(&c, 8)?, be64(&c, 10)?);
    if exp & 0x7fff == 0x7fff {
        return fail("取樣率不正確");
    }
    let rate = if mantissa == 0 { 0.0 } else { mantissa as f64 * 2f64.powi((exp & 0x7fff) as i32 - 16383 - 63) };
    let rate = if exp & 0x8000 != 0 { -rate } else { rate }.trunc();
    if !rate.is_finite() || rate < 0.0 {
        return fail("取樣率不正確");
    }
    let dur = if rate > 0.0 { frames as f64 / rate } else { 0.0 };
    let p = Parsed { rate: rate as i64, bits: bits as i16 as i64, dur, ..Default::default() };
    tagged(src, find(&all, "ID3").ok().map(|c| c.at), p)
}

pub fn dff(src: &mut Src) -> R<Parsed> {
    let root = FRM8.root(src)?;
    let all = FRM8.children(src, &root, 4)?;
    let prop = find(&all, "PROP")?.clone();
    let (mut rate, mut channels, mut packing) = (0u32, 0u16, String::new());
    if prop.name == "SND " {
        for c in FRM8.children(src, &prop, 4)? {
            match c.id.as_str() {
                "FS" if c.size == 4 => rate = be32(&src.at(c.at, 4)?, 0)?,
                "CHNL" if c.size >= 2 => channels = be16(&src.at(c.at, 2)?, 0)?,
                "CMPR" if c.size >= 4 => packing = String::from_utf8_lossy(&src.exact(c.at, 4)?).trim_end().to_string(),
                _ => {}
            }
        }
    }
    let mut p = Parsed { rate: rate as i64, bits: 1, ..Default::default() };
    if packing == "DSD" {
        let n = find(&all, "DSD")?.size as f64 * 8.0 / channels.max(1) as f64;
        p.dur = if rate > 0 { n / rate as f64 } else { 0.0 };
    } else if packing == "DST" {
        let dst = find(&all, "DST")?.clone();
        // 每一格聲音都是一個子區塊，只需要第一個
        let first = FRM8.chunk(src, dst.at)?.filter(|c| c.id == "FRTE").ok_or("沒有 FRTE 區塊")?;
        if first.size >= 6 {
            let b = src.exact(first.at, 6)?;
            let (frames, per) = (be32(&b, 0)?, be16(&b, 4)?);
            p.dur = if per > 0 { frames as f64 / per as f64 } else { 0.0 };
        }
    }
    tagged(src, find(&all, "ID3").ok().map(|c| c.at), p)
}

/// DFF 沒有 ID3 時，從 DIIN 區塊讀 Shift-JIS 的曲名與演出者。
pub fn diin(src: &mut Src) -> R<Raw> {
    let (mut r, mut at) = (Raw::new(), 16u64);
    for _ in 0..MAX_CHUNKS {
        let h = src.at(at, 12)?;
        if h.len() < 12 {
            break;
        }
        let (n, start) = (be64(&h, 4)?, at + 12);
        if n > src.len - start {
            break;
        }
        if &h[..4] != b"DIIN" {
            at = start + n + (n & 1);
            continue;
        }
        let end = start + n;
        at = start;
        while at + 12 <= end {
            let h = src.exact(at, 12)?;
            let (n, start) = (be64(&h, 4)?, at + 12);
            if n > end - start {
                break;
            }
            at = start + n + (n & 1);
            let key = match &h[..4] {
                b"DITI" => "title",
                b"DIAR" => "artist",
                _ => continue,
            };
            let body = src.at(start, n.min(65536))?;
            if body.len() >= 4 {
                let len = be32(&body, 0)? as usize;
                let text = &body[4..body.len().min(4usize.saturating_add(len))];
                if let Some(s) = encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(text) {
                    r.insert(key, vec![s.into_owned()]);
                }
            }
        }
        break;
    }
    Ok(r)
}

pub fn dsf(src: &mut Src) -> R<Parsed> {
    let h = src.exact(0, 28 + 52 + 12)?;
    let ok = &h[..4] == b"DSD " && le64(&h, 4)? == 28 && &h[28..32] == b"fmt " && le64(&h, 32)? == 52
        && le32(&h, 40)? == 1 && le32(&h, 44)? == 0 && &h[80..84] == b"data" && le64(&h, 84)? >= 12;
    let (rate, samples, tag) = (le32(&h, 56)?, le64(&h, 64)?, le64(&h, 20)?);
    if !ok || rate == 0 {
        return fail("DSF 檔頭不正確");
    }
    let p = Parsed { rate: rate as i64, bits: 1, dur: samples as f64 / rate as f64, ..Default::default() };
    tagged(src, (tag != 0).then_some(tag), p)
}
