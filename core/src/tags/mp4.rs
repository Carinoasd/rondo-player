//! m4a：AAC 與 ALAC。
use super::genres::GENRES;
use super::reader::*;
use super::pics::Pics;
use super::vorbis::{pick, MAP};
use super::{Parsed, Raw};
use std::collections::HashMap;

const CONTAINERS: &[&[u8; 4]] = &[b"moov", b"udta", b"trak", b"mdia", b"meta", b"ilst", b"stbl", b"minf", b"moof", b"traf"];
/// 正常檔案只有七、八層；做壞的檔案可以疊到讓程式耗盡堆疊。
const MAX_DEPTH: usize = 32;
/// 子區塊的長度可以超出上一層，同一段內容會被解析很多次；切得很碎的正常檔案也只有幾萬個。
const MAX_ATOMS: usize = 200_000;

struct Atom {
    name: [u8; 4],
    /// 內容的範圍（檔案位置）
    at: u64,
    end: u64,
    children: Vec<Atom>,
}

impl Atom {
    fn get(&self, path: &[&[u8; 4]]) -> Option<&Atom> {
        let Some((name, rest)) = path.split_first() else { return Some(self) };
        self.children.iter().find(|c| c.name == **name)?.get(rest)
    }

    fn need(&self, path: &[&[u8; 4]]) -> R<&Atom> {
        self.get(path).ok_or_else(|| "MP4 結構不完整".into())
    }

    fn data(&self, src: &mut Src) -> R<Vec<u8>> {
        src.exact(self.at, self.end - self.at)
    }
}

fn atom(src: &mut Src, off: u64, depth: usize, count: &mut usize) -> R<Atom> {
    *count += 1;
    if depth > MAX_DEPTH || *count > MAX_ATOMS {
        return fail("MP4 層數或區塊過多");
    }
    let h = src.exact(off, 8)?;
    let (mut at, mut len) = (off + 8, be32(&h, 0)? as u64);
    let name = [h[4], h[5], h[6], h[7]];
    match len {
        1 => {
            len = be64(&src.exact(at, 8)?, 0)?;
            at += 8;
            if len < 16 {
                return fail("MP4 長度不正確");
            }
        }
        0 if depth == 0 => len = src.len - off,
        0..8 => return fail("MP4 長度不正確"),
        _ => {}
    }
    let end = off.saturating_add(len);
    let mut a = Atom { name, at, end, children: Vec::new() };
    if CONTAINERS.contains(&&name) {
        let mut pos = at + if &name == b"meta" { 4 } else { 0 };
        while pos < end {
            let c = atom(src, pos, depth + 1, count)?;
            pos = c.end;
            a.children.push(c);
        }
    }
    Ok(a)
}

pub fn mp4(src: &mut Src) -> R<Parsed> {
    let mut root = Atom { name: *b"root", at: 0, end: src.len, children: Vec::new() };
    let (mut pos, mut count) = (0u64, 0);
    while pos.saturating_add(8) <= src.len {
        let a = atom(src, pos, 0, &mut count)?;
        pos = a.end;
        root.children.push(a);
    }
    let mut p = info(src, root.need(&[b"moov"])?)?;
    if let Some(ilst) = root.get(&[b"moov", b"udta", b"meta", b"ilst"]) {
        tags(src, ilst, &mut p)?;
    }
    Ok(p)
}

/// 聲音軌的說明（`stsd` 的第一項，從種類開始）與長度（秒）。
pub(super) fn track(src: &mut Src) -> R<(Vec<u8>, f64)> {
    let (mut pos, mut count) = (0u64, 0);
    while pos.saturating_add(8) <= src.len {
        let a = atom(src, pos, 0, &mut count)?;
        pos = a.end;
        if &a.name != b"moov" {
            continue;
        }
        for t in a.children.iter().filter(|c| &c.name == b"trak") {
            let h = t.need(&[b"mdia", b"hdlr"])?.data(src)?;
            if h.get(8..12) == Some(b"soun") {
                let d = t.need(&[b"mdia", b"minf", b"stbl", b"stsd"])?.data(src)?;
                return Ok((d.get(12..).ok_or("stsd 不完整")?.to_vec(), duration(&t.need(&[b"mdia", b"mdhd"])?.data(src)?, false)?));
            }
        }
    }
    fail("沒有聲音")
}

/// 每個 `covr` 裡的每一張圖。不管放在哪一層；一段看不懂就跳過那一段，不影響別的。
pub fn pictures(src: &mut Src, at: u64, out: &mut Pics) -> R<()> {
    let end = src.len;
    look(src, at, end, 0, &mut 0, &mut |src, a, deep| {
        // 舊的程式把種類寫錯，依內容認
        if deep && &a.name == b"data" && a.end > a.at + 8 && out.fits(a.end - a.at - 8) {
            out.add(3, src.at(a.at + 8, a.end - a.at - 8)?);
        }
        Ok(())
    })
}

/// 文字，不管 `ilst` 放在哪一層；先看到的優先。
pub fn texts(src: &mut Src, at: u64) -> R<Raw> {
    let (end, mut raw, mut low) = (src.len, Raw::new(), HashMap::new());
    let r = look(src, at, end, 0, &mut 0, &mut |src, a, _| {
        if a.end - a.at < 1 << 20 {
            let mut one = Raw::new();
            let _ = item(src, a, &mut one, &mut low);
            for (k, v) in one {
                raw.entry(k).or_insert(v);
            }
        }
        Ok(())
    });
    fill(src, &mut raw, low);
    if raw.is_empty() { r.map(|_| raw) } else { Ok(raw) }
}

/// 走過每一層，把標籤裡的項目交給 `each`；最後一個參數是在不在 `covr` 裡。
fn look(src: &mut Src, mut at: u64, end: u64, depth: usize, count: &mut usize, each: &mut dyn FnMut(&mut Src, &Atom, bool) -> R<()>) -> R<()> {
    while at + 8 <= end {
        *count += 1;
        if depth > 8 || *count > 20_000 {
            return fail("MP4 層數或區塊過多");
        }
        let h = src.at(at, 16)?;
        let (mut head, mut n) = (8, be32(&h, 0)? as u64);
        if n == 1 {
            (head, n) = (16, be64(&h, 8).unwrap_or(0));
        } else if n == 0 && depth == 0 {
            n = end - at;
        }
        if n < head {
            // `udta` 結尾常有四個零；其他的是寫壞了
            return if depth == 0 || h[..4] == [0; 4] { Ok(()) } else { fail("MP4 長度不正確") };
        }
        let (body, next) = (at + head, at.saturating_add(n).min(end));
        match &h[4..8] {
            b"moov" | b"udta" | b"ilst" => look(src, body, next, depth + 1, count, each)?,
            b"covr" => look(src, body, next, 4, count, each)?,
            // 有些檔案沒有寫版本的四個位元組
            b"meta" => {
                let bare = src.at(body + 4, 4)? == b"hdlr";
                look(src, body + if bare { 0 } else { 4 }, next, depth + 1, count, each)?;
            }
            _ => each(src, &Atom { name: [h[4], h[5], h[6], h[7]], at: body, end: next, children: Vec::new() }, depth > 3)?,
        }
        at = next;
    }
    Ok(())
}

fn info(src: &mut Src, moov: &Atom) -> R<Parsed> {
    let mut p = Parsed::default();
    let mut sound = None;
    for trak in moov.children.iter().filter(|c| &c.name == b"trak") {
        let h = trak.need(&[b"mdia", b"hdlr"])?;
        if h.end > src.len {
            return fail("檔案不完整");
        }
        if src.at(h.at, 12.min(h.end - h.at))?.get(8..12) == Some(b"soun") {
            sound = Some(trak);
            break;
        }
    }
    // 沒有聲音軌時退而求其次，用整個檔案的長度
    let Some(trak) = sound else {
        if let Some(h) = moov.get(&[b"mvhd"]) {
            p.dur = duration(&h.data(src)?, true)?;
        }
        return Ok(p);
    };
    p.dur = duration(&trak.need(&[b"mdia", b"mdhd"])?.data(src)?, false)?;
    let Some(stsd) = trak.get(&[b"mdia", b"minf", b"stbl", b"stsd"]) else { return Ok(p) };
    let d = stsd.data(src)?;
    if d.first() != Some(&0) {
        return fail("stsd 不正確");
    }
    if be32(&d, 4)? == 0 {
        return Ok(p);
    }
    let len = be32(&d, 8)? as usize;
    let kind = d.get(12..16).ok_or("stsd 不完整")?;
    let e = d.get(16..8usize.saturating_add(len)).ok_or("stsd 不完整")?;
    p.bits = be16(e, 18)? as i64;
    p.rate = (be32(e, 24)? >> 16) as i64;
    let extra = e.get(28..).unwrap_or_default();
    let body = extra.get(8..be32(extra, 0)? as usize).ok_or("stsd 不完整")?;
    match (kind, &extra[4..8]) {
        (b"alac", b"alac") => {
            if body.first() != Some(&0) {
                return fail("alac 不正確");
            }
            // 有些檔案外層固定寫 44100，實際規格在這裡
            if *body.get(8).ok_or("alac 不完整")? == 0 {
                p.bits = *body.get(9).ok_or("alac 不完整")? as i64;
                p.rate = be32(body, 24)? as i64;
            }
        }
        (b"mp4a", b"esds") => {
            if let Some(rate) = aac_rate(body)? {
                p.rate = rate as i64;
            }
        }
        _ => {}
    }
    Ok(p)
}

fn duration(d: &[u8], movie: bool) -> R<f64> {
    let (unit, len) = match d.first() {
        Some(0) => (be32(d, 12)?, be32(d, 16)? as u64),
        Some(1) => (be32(d, 20)?, be64(d, 24)?),
        _ if movie => return Ok(0.0),
        _ => return fail("mdhd 不正確"),
    };
    Ok(if unit == 0 { 0.0 } else { len as f64 / unit as f64 })
}

/// 描述區塊的長度，最多四個位元組。
fn descriptor(b: &mut Bits) -> R<usize> {
    let mut n = 0;
    for _ in 0..4 {
        let x = b.get(8)?;
        n = n << 7 | (x & 0x7f) as usize;
        if x & 0x80 == 0 {
            return Ok(n);
        }
    }
    fail("描述區塊不正確")
}

/// 編碼設定裡寫的實際取樣率；沒有明講時回傳 None，用外層的值。
fn aac_rate(body: &[u8]) -> R<Option<u32>> {
    if body.first() != Some(&0) {
        return fail("esds 不正確");
    }
    let mut b = Bits::new(body.get(4..).ok_or("esds 不完整")?);
    if b.get(8)? != 3 {
        return fail("esds 不正確");
    }
    descriptor(&mut b)?;
    b.get(16)?;
    let (depends, url, ocr) = (b.get(1)?, b.get(1)?, b.get(1)?);
    b.get(5)?;
    if depends == 1 {
        b.get(16)?;
    }
    if url == 1 {
        for _ in 0..b.get(8)? {
            b.get(8)?;
        }
    }
    if ocr == 1 {
        b.get(16)?;
    }
    if b.get(8)? != 4 {
        return fail("esds 不正確");
    }
    let n = descriptor(&mut b)?;
    let (kind, stream) = (b.get(8)?, b.get(6)?);
    b.get(2 + 24)?;
    b.get(32)?;
    b.get(32)?;
    if (kind, stream) != (0x40, 5) || n == 13 || b.get(8)? != 5 {
        return Ok(None);
    }
    let n = descriptor(&mut b)?;
    let end = (b.pos / 8 + n).min(body.len() - 4);
    let mut b = Bits::new(&body[4 + b.pos / 8..4 + end.max(b.pos / 8)]);
    specific(&mut b)
}

fn object_type(b: &mut Bits) -> R<u32> {
    let t = b.get(5)?;
    Ok(if t == 31 { 32 + b.get(6)? } else { t })
}

fn frequency(b: &mut Bits) -> R<u32> {
    const FREQS: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    let i = b.get(4)?;
    if i == 15 { b.get(24) } else { Ok(FREQS.get(i as usize).copied().unwrap_or(0)) }
}

fn specific(b: &mut Bits) -> R<Option<u32>> {
    let some = |r: u32| Ok((r != 0).then_some(r));
    let mut kind = object_type(b)?;
    let rate = frequency(b)?;
    let channels = b.get(4)?;
    if matches!(kind, 5 | 29) {
        return some(frequency(b)?);
    }
    // SBR 沒有明講時，24 kHz 以下可能是兩倍，不猜
    let unsure = if matches!(kind, 1..=4 | 6 | 17 | 19 | 20 | 22) && rate <= 24000 { 0 } else { rate };
    if !matches!(kind, 1..=4 | 6 | 7 | 17 | 19..=23) || channels == 0 {
        return some(unsure);
    }
    b.get(1)?;
    if b.get(1)? == 1 {
        b.get(14)?;
    }
    let ext = b.get(1)?;
    if matches!(kind, 6 | 20) {
        b.get(3)?;
    }
    if ext == 1 {
        if kind == 22 {
            b.get(16)?;
        }
        if matches!(kind, 17 | 19 | 20 | 23) {
            b.get(3)?;
        }
        if b.get(1)? != 0 {
            return some(unsure);
        }
    }
    if matches!(kind, 17 | 19..=23) && b.get(2)? >= 2 {
        return some(unsure);
    }
    if b.left() >= 16 && b.get(11)? == 0x2b7 {
        kind = object_type(b)?;
        if matches!(kind, 5 | 22) {
            return if b.get(1)? == 1 { some(frequency(b)?) } else { some(rate) };
        }
    }
    some(unsure)
}

/// ilst 裡每個項目的值：（型別, 內容）。
fn values(d: &[u8]) -> Option<Vec<(u32, &[u8])>> {
    let (mut pos, mut out) = (0usize, Vec::new());
    while pos < d.len() {
        let n = be32(d, pos).ok()? as usize;
        if d.get(pos + 4..pos + 8)? != b"data" || n < 16 {
            return None;
        }
        out.push((be32(d, pos + 8).ok()? & 0xff_ffff, d.get(pos + 16..pos.checked_add(n)?)?));
        pos += n;
    }
    Some(out)
}

/// 自訂欄位（`mean`、`name`、`data` 三塊）放進 `low`，名稱換成 FLAC 的寫法；不認得的、寫壞的就當作沒有。
/// 好幾個值時，有的程式放在同一項，有的（foobar2000）重複好幾項。
fn own(d: &[u8], low: &mut HashMap<String, Vec<String>>) -> Option<()> {
    let (mut pos, mut name) = (0usize, None);
    while pos < d.len() {
        let end = pos.checked_add(be32(d, pos).ok()? as usize)?;
        match d.get(pos + 4..pos + 8)? {
            b"name" => {
                let s = std::str::from_utf8(d.get(pos + 12..end)?).ok()?.to_ascii_lowercase();
                // FLAC 的「MUSICBRAINZ_ALBUMID」，在這裡是「MusicBrainz Album Id」
                let s = s.strip_prefix("musicbrainz ").map(|x| format!("musicbrainz_{}", x.replace(' ', ""))).unwrap_or(s);
                name = Some(s).filter(|s| MAP.iter().any(|x| x.1.contains(&s.as_str())));
            }
            b"data" => low.entry(name.clone()?).or_default().push(std::str::from_utf8(d.get(pos + 16..end)?).ok()?.to_string()),
            _ => {}
        }
        pos = end.max(pos + 8);
    }
    None
}

/// 原本的位置沒有寫的，才看自訂欄位；優先順序和 FLAC 相同。0.8.0 以前不看。
fn fill(src: &Src, raw: &mut Raw, low: HashMap<String, Vec<String>>) {
    for (k, v) in if src.old { Raw::new() } else { pick(low) } {
        raw.entry(k).or_insert(v);
    }
}

fn tags(src: &mut Src, ilst: &Atom, p: &mut Parsed) -> R<()> {
    let (mut raw, mut low) = (Raw::new(), HashMap::new());
    for a in &ilst.children {
        if a.end > src.len {
            return fail("標籤不完整");
        }
        item(src, a, &mut raw, &mut low)?;
    }
    fill(src, &mut raw, low);
    p.raw = raw;
    Ok(())
}

/// `ilst` 裡的一項；`low` 是最後才挑的，見 `fill`。
fn item(src: &mut Src, a: &Atom, raw: &mut Raw, low: &mut HashMap<String, Vec<String>>) -> R<()> {
    const TEXT: &[(&[u8; 4], &str)] = &[
        (b"\xa9nam", "title"), (b"\xa9ART", "artist"), (b"\xa9alb", "album"), (b"aART", "albumartist"), (b"\xa9wrt", "composer"),
        (b"\xa9gen", "genre"), (b"\xa9day", "date"), (b"cprt", "copyright"),
        (b"\xa9lyr", "lyrics"),
        (b"sonm", "title_sort"), (b"soar", "artist_sort"), (b"soal", "album_sort"), (b"soaa", "albumartist_sort"), (b"soco", "composer_sort"),
    ];
    const MORE: &[(&[u8; 4], &str)] = &[(b"\xa9arg", "arranger"), (b"\xa9isr", "isrc"), (b"\xa9lab", "label"), (b"\xa9pub", "publisher")];
    let more = MORE.iter().find(|t| *t.0 == a.name);
    if let Some((_, key)) = more.or_else(|| TEXT.iter().find(|t| *t.0 == a.name)) {
        let d = a.data(src)?;
        let Some(v) = values(&d) else { return Ok(()) };
        let text: Option<Vec<String>> = v.iter().map(|(flags, b)| {
            (*flags <= 1).then(|| std::str::from_utf8(b).ok().map(str::to_string)).flatten()
        }).collect();
        let to = if more.is_some() { low.entry(key.to_string()).or_default() } else { raw.entry(key).or_default() };
        to.extend(text.unwrap_or_default());
    } else if matches!(&a.name, b"trkn" | b"disk") {
        let key = if &a.name == b"trkn" { "track" } else { "disc" };
        let d = a.data(src)?;
        for (_, b) in values(&d).unwrap_or_default() {
            let n = be16(b, 2)?;
            raw.entry(key).or_insert_with(|| vec![n.to_string()]);
        }
    } else if &a.name == b"gnre" {
        let d = a.data(src)?;
        let names: Option<Vec<String>> = values(&d).unwrap_or_default().iter().map(|(_, b)| {
            let n = be16(b, 0).ok().filter(|_| b.len() == 2)? as usize;
            GENRES.get(n.checked_sub(1).unwrap_or(GENRES.len() - 1)).map(|g| g.to_string())
        }).collect();
        raw.entry("genre").or_default().extend(names.unwrap_or_default());
    } else if &a.name == b"----" {
        let d = a.data(src)?;
        own(&d, low);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parsed(bytes: &[u8]) -> R<Parsed> {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.m4a");
        std::fs::write(&p, bytes).unwrap();
        mp4(&mut Src::open(&p).unwrap())
    }

    fn head(len: usize, name: &[u8]) -> Vec<u8> {
        [&(len as u32).to_be_bytes()[..], name].concat()
    }

    fn boxed(name: &[u8], body: &[u8]) -> Vec<u8> {
        [head(body.len() + 8, name), body.to_vec()].concat()
    }

    fn values(all: &[&str]) -> Vec<u8> {
        all.iter().flat_map(|v| boxed(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], v.as_bytes()].concat())).collect()
    }

    fn own(name: &str, all: &[&str]) -> Vec<u8> {
        boxed(b"----", &[boxed(b"mean", b"\0\0\0\0com.apple.iTunes"), boxed(b"name", &[&[0; 4], name.as_bytes()].concat()), values(all)].concat())
    }

    /// 各家程式的寫法都讀得到，和同樣內容的 FLAC 相同；照以前的方法讀（認出搬走的檔案）時一項都不多。
    /// 名稱照 Picard、Mp3tag 公開的對照表與 Hydrogenaudio 的 Tag Mapping。
    #[test]
    fn custom_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("檔名.m4a");
        let save = |items: &[Vec<u8>], sound: &[u8]| {
            let meta = boxed(b"meta", &[&[0; 4][..], &boxed(b"ilst", &items.concat())].concat());
            std::fs::write(&p, [boxed(b"ftyp", b"M4A mp42"), boxed(b"moov", &[sound, &boxed(b"udta", &meta)].concat())].concat()).unwrap();
            [crate::tags::read(&p), crate::tags::plain(&p, false)]
        };
        let base = || vec![boxed(b"\xa9nam", &values(&["曲"])), boxed(b"\xa9ART", &values(&["演出者"])), boxed(b"\xa9wrt", &values(&["作曲者"]))];
        let [was, _] = save(&base(), b"");
        assert_eq!((&was["title"], &was["artist"], was.as_object().unwrap().len()), (&json!("曲"), &json!(["演出者"]), 10));
        let id = |n: u8| format!("{n:08}-0000-4000-8000-000000000000");
        let mb = |kind: &str, n: u8| own(&format!("MusicBrainz {kind} Id"), &[&id(n)]);
        for (who, items, more) in [
            // 編號有好幾種：「Track」是錄音，和專輯、演出者的都不能弄混
            ("Picard", vec![own("LYRICIST", &["作詞甲", "作詞乙"]), own("LABEL", &["廠牌"]), own("CATALOGNUMBER", &["ABCD-1234"]), own("ISRC", &["JPAB01234567"]),
                            mb("Release Group", 1), mb("Album Artist", 2), mb("Release Track", 3), mb("Work", 4), mb("Track", 5), mb("Artist", 6), mb("Album", 7), mb("Original Album", 8)],
                json!({"lyricist": ["作詞甲", "作詞乙"], "label": "廠牌", "catalog": "ABCD-1234", "isrc": "JPAB01234567", "mb_track": id(5), "mb_artist": id(6), "mb_album": id(7)})),
            ("Mp3tag", vec![boxed(b"\xa9pub", &values(&["廠牌"])), own("LYRICIST", &["作詞者"]), own("ARRANGER", &["編曲者"])], json!({"label": "廠牌", "lyricist": ["作詞者"], "arranger": ["編曲者"]})),
            ("dBpoweramp", vec![own("ORGANIZATION", &["廠牌"])], json!({"label": "廠牌"})),
            ("foobar2000", vec![own("lyricist", &["作詞甲"]), own("lyricist", &["作詞乙"])], json!({"lyricist": ["作詞甲", "作詞乙"]})),
            ("官方的位置", [("\u{a9}arg", "編曲者"), ("\u{a9}isr", "JPAB01234567"), ("\u{a9}lab", "廠牌")].iter().map(|(k, v)| boxed(&k.chars().map(|c| c as u8).collect::<Vec<_>>(), &values(&[v]))).collect(),
                json!({"arranger": ["編曲者"], "isrc": "JPAB01234567", "label": "廠牌"})),
            ("好幾個都有", vec![boxed(b"\xa9pub", &values(&["丙"])), own("LABEL", &["乙"]), own("ORGANIZATION", &["甲"]), own("COMPOSER", &["別人"])], json!({"label": "甲"})),
            ("寫壞的不影響別的", vec![own("LYRICIST", &[]), boxed(b"----", &boxed(b"name", b"\0\0\0\0LABEL")), boxed(b"----", b"\0\0\0\xffname"), own("iTunNORM", &["x"]), own("LABEL", &["\u{fffd}", "廠牌"])], json!({"label": "廠牌"})),
        ] {
            let mut want = was.clone();
            want.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            let items = [base(), items].concat();
            assert_eq!(save(&items, b""), [want.clone(), was.clone()], "{who}");
            // 聲音的部分寫壞、只能用寬鬆的方法找的，也一樣
            let [now, _] = save(&items, b"\0\0\0\x0ctrakbad!");
            assert_eq!((&now["ok"], now["lyricist"][0].as_str(), &now["label"]), (&json!(false), want["lyricist"][0].as_str(), &want["label"]), "{who}");
        }
        // foobar2000 1.3 有好幾個值時全部寫在自訂欄位，原本的位置是空的
        let [now, old] = save(&[&base()[..1], &[own("ARTIST", &["演出甲"]), own("ARTIST", &["演出乙"])]].concat(), b"");
        assert_eq!((&now["artist"], old.get("artist")), (&json!(["演出甲", "演出乙"]), None));
    }

    /// 子區塊自報的長度可以超出上一層，讓同一段內容被重複解析；層數一多就是幾何級數，1 KB 就能用掉 1.7 GB。
    #[test]
    fn overlapping_atoms_are_not_parsed_forever() {
        let (levels, groups) = (6, 6);
        let size = groups * 24;
        let mut body = Vec::new();
        for l in 0..levels {
            for i in 0..groups {
                let (at, next) = (l * size + i * 24, (l + 1) * size);
                let end = next + if l + 1 < levels { size } else { 8 };
                body.extend([head(24, b"trak"), head(end - at - 8, b"trak"), head(next - at - 16, b"free")].concat());
            }
        }
        body.extend(head(8, b"free"));
        assert!(body.len() < 1000);
        let e = parsed(&[head(body.len() + 8, b"moov"), body].concat()).err().unwrap();
        assert!(e.contains("過多"), "{e}");
    }

    /// 每一軌的 hdlr 都說自己一直到檔尾：只需要開頭幾個位元組，不能每次都把整個檔案讀進來。
    #[test]
    fn long_hdlr_is_not_read_whole() {
        let (n, tail) = (3000, 40 << 20);
        let body: Vec<u8> = (0..n).flat_map(|i| [head(24, b"trak"), head(16, b"mdia"), head((n - i) * 24 - 16 + tail, b"hdlr")].concat()).collect();
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.m4a");
        std::fs::write(&p, [head(body.len() + 8, b"moov"), body, head(tail, b"free")].concat()).unwrap();
        std::fs::OpenOptions::new().write(true).open(&p).unwrap().set_len((8 + n * 24 + tail) as u64).unwrap();
        let t = std::time::Instant::now();
        assert!(mp4(&mut Src::open(&p).unwrap()).is_ok());
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    }
}
