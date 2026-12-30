//! MKA：外殼是 Matroska（EBML），一個元素是「代號、長度、內容」，內容裡可以再裝元素。
//! 要的幾塊（長度、音軌、標籤、附件）多半在檔頭，mkvmerge 把標籤放在檔尾；檔頭的目錄（SeekHead）寫著各在哪裡，照著跳過去就好。
//! 層數由這裡的程式決定，不照檔案寫的往下鑽，所以每個位元組最多只會看固定的幾次。
use super::pics::Pics;
use super::reader::*;
use super::{asf, clean, loose, vorbis, Codec, Parsed, Raw, Sound};
use std::collections::HashMap;

const EBML: u32 = 0x1a45_dfa3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114d_9b74;
const INFO: u32 = 0x1549_a966;
const TRACKS: u32 = 0x1654_ae6b;
const TAGS: u32 = 0x1254_c367;
const ATTACHMENTS: u32 = 0x1941_a469;
const CLUSTER: u32 = 0x1f43_b675;

/// 開頭這麼長的內容，認格式時就讀進緩衝了，看幾次都不必再等。
const NEAR: u64 = 30 << 10;
/// 目錄沒寫的東西在檔尾這一段裡找。
const TAIL: u64 = 256 << 10;
/// 文字、音軌的說明一塊最多讀這麼多。
const MAX_BLOCK: u64 = 4 << 20;

pub(super) const SECRET: &str = "有加密，不能播放";
pub(super) const FOREIGN: &str = "不支援裡面這種聲音";
pub(super) const SILENT: &str = "檔案裡沒有聲音";

pub fn is(_src: &mut Src, _at: u64, h: &[u8]) -> R<bool> {
    Ok(h.starts_with(&EBML.to_be_bytes()))
}

pub fn read(src: &mut Src, at: u64) -> R<Parsed> {
    let mut f = Shape::new(src, at)?;
    let track = f.track(src)?;
    let info = f.info(src)?;
    let raw = f.texts(src, track.as_ref(), &info)?;
    let Some(t) = track else {
        return Ok(Parsed { raw, err: Some(SILENT.into()), ..Default::default() });
    };
    let s = t.sound(src, &f, info.dur)?;
    let mut dur = match s.frames {
        Some(n) => n as f64 / f64::from(s.rate),
        None => info.dur,
    };
    if dur == 0.0 {
        dur = f.last(src, &t, info.scale)?;
    }
    let bits = if s.codec == Codec::MkaLossless { s.bits.into() } else { 0 };
    Ok(Parsed { raw, dur, rate: s.rate.into(), bits, err: t.locked().map(Into::into) })
}

pub fn sound(src: &mut Src, at: u64) -> R<Sound> {
    let mut f = Shape::new(src, at)?;
    let Some(t) = f.track(src)? else { return fail(SILENT) };
    let info = f.info(src)?;
    t.sound(src, &f, info.dur)
}

pub fn locked(src: &mut Src, at: u64) -> R<Option<&'static str>> {
    let track = Shape::new(src, at)?.track(src)?;
    Ok(track.map_or(Some(SILENT), |t| t.locked()))
}

/// 只要文字，比 `read` 寬鬆：聲音看不懂、有一項寫壞時，其他的照樣讀。
pub fn texts(src: &mut Src, at: u64) -> R<Raw> {
    let soft = |e: String| if e.starts_with(UNREADABLE) { Err(e) } else { Ok(None) };
    let mut f = Shape::new(src, at)?;
    let track = f.track(src).or_else(soft)?;
    let info = f.info(src)?;
    f.texts(src, track.as_ref(), &info)
}

/// 內嵌的圖。讀進來之前先問 `out.fits`。
pub fn pictures(src: &mut Src, at: u64, out: &mut Pics) -> R<()> {
    let mut f = Shape::new(src, at)?;
    // 影片會附好幾百個字型；看過這麼多項就算了
    let (mut all, mut left) = (Vec::new(), 2000);
    for (mut at, size) in f.places(src, ATTACHMENTS)? {
        let end = at.saturating_add(size).min(src.len);
        while left > 0 {
            left -= 1;
            let Some(e) = Item::at(src, at)?.filter(|e| e.at < end) else { break };
            if e.id == 0x61a7 {
                all.extend(attached(src, e.at, e.end(end), &mut left)?);
            }
            at = e.end(end);
        }
    }
    all.sort_by_key(|p| p.0);
    let best = all.first().map(|p| p.0);
    for (rank, at, size) in all {
        if out.fits(size) {
            out.add(if Some(rank) == best { 3 } else { 0 }, src.at(at, size)?);
        }
    }
    Ok(())
}

/// 一個附件是圖的話：（多像封面, 內容在哪裡, 多長）。
fn attached(src: &mut Src, mut at: u64, end: u64, left: &mut u32) -> R<Option<(u8, u64, u64)>> {
    let (mut name, mut mime, mut about, mut data) = (None, None, String::new(), None);
    while *left > 0 {
        *left -= 1;
        // 圖很大，名稱多半寫在前面；都有了就不必跳到後面去看
        if name.is_some() && mime.is_some() && data.is_some() {
            break;
        }
        let Some(e) = Item::at(src, at)?.filter(|e| e.at < end) else { break };
        let stop = e.end(end);
        let mut word = || src.at(e.at, (stop - e.at).min(1024)).map(|b| text(&b).to_lowercase());
        match e.id {
            0x466e => name = Some(word()?),
            0x4660 => mime = Some(word()?),
            0x467e => about = word()?,
            0x465c => data = Some((e.at, stop - e.at)),
            _ => {}
        }
        at = stop;
    }
    let (name, mime) = (name.unwrap_or_default(), mime.unwrap_or_default());
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
    let image = mime.starts_with("image/") || matches!(ext, "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp");
    // 前四個是 Matroska 規定的名稱：直的或正方形的、橫的，以及各自的縮圖
    let rank = match stem {
        "cover" => 0,
        "cover_land" => 2,
        "small_cover" => 3,
        "small_cover_land" => 4,
        s if s.contains("front") || about.contains("front") => 1,
        s if s.contains("back") || about.contains("back") => 6,
        _ => 5,
    };
    Ok(data.filter(|_| image).map(|(at, size)| (rank, at, size)))
}

/// 一個元素：代號、內容的位置、長度。長度沒寫（邊錄邊寫）時是 None。
#[derive(Clone, Copy)]
struct Item {
    id: u32,
    at: u64,
    size: Option<u64>,
}

impl Item {
    fn at(src: &mut Src, off: u64) -> R<Option<Self>> {
        let h = src.at(off, 12)?;
        Ok(Self::parse(&h).map(|e| Item { at: off + e.at, ..e }))
    }

    /// 開頭那個位元組前面有幾個 0，就還有幾個位元組。
    fn parse(b: &[u8]) -> Option<Self> {
        let n = b.first()?.leading_zeros() as usize + 1;
        let m = b.get(n)?.leading_zeros() as usize + 1;
        if n > 4 || m > 8 {
            return None;
        }
        let size = number(b.get(n..n + m)?) & ((1 << (7 * m)) - 1);
        Some(Item { id: number(&b[..n]) as u32, at: (n + m) as u64, size: (size != (1 << (7 * m)) - 1).then_some(size) })
    }

    /// 內容在哪裡結束；寫得比外層長、或沒寫的，到外層為止。
    fn end(&self, outer: u64) -> u64 {
        self.at.saturating_add(self.size.unwrap_or(u64::MAX)).min(outer).max(self.at)
    }
}

/// 記憶體裡的每個子元素。外層被切斷時，最後一個會比較短。
fn kids(b: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut rest = b;
    std::iter::from_fn(move || {
        let e = Item::parse(rest)?;
        let end = e.end(rest.len() as u64) as usize;
        let body = rest.get(e.at as usize..end)?;
        rest = &rest[end..];
        Some((e.id, body))
    })
}

fn number(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0, |n, x| n << 8 | u64::from(*x))
}

fn float(b: &[u8]) -> f64 {
    match b.len() {
        4 => f64::from(f32::from_bits(number(b) as u32)),
        8 => f64::from_bits(number(b)),
        _ => 0.0,
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim_end_matches('\0').to_string()
}

struct Info {
    /// 秒；沒寫時是 0
    dur: f64,
    /// 時間的一格是幾奈秒
    scale: f64,
    title: String,
}

/// 檔案的大樣：哪一塊在哪裡。
struct Shape {
    seg: u64,
    /// 外殼寫的結尾在檔案裡，沒有被切斷
    whole: bool,
    end: u64,
    /// （代號, 內容的位置, 長度）
    found: Vec<(u32, u64, u64)>,
    /// 目錄寫的：（代號, 元素的位置）
    seeks: Vec<(u32, u64)>,
    /// 走到哪裡：找到的話，是第一塊聲音的位置
    next: u64,
    /// 檔尾那一段，以及它從哪裡開始
    tail: Option<(u64, Vec<u8>)>,
}

impl Shape {
    fn new(src: &mut Src, first: u64) -> R<Self> {
        let e = Item::at(src, first)?.filter(|e| e.id == EBML).ok_or("不是 Matroska")?;
        let size = e.size.ok_or("不是 Matroska")?;
        let head = src.at(e.at, size.min(4096))?;
        if !kids(&head).any(|(id, b)| id == 0x4282 && matches!(&text(b)[..], "matroska" | "webm")) {
            return fail("不是 Matroska");
        }
        let mut at = e.at.saturating_add(size);
        let mut seg = None;
        for _ in 0..8 {
            let Some(e) = Item::at(src, at)? else { break };
            if e.id == SEGMENT {
                seg = Some(e);
                break;
            }
            at = e.end(src.len);
        }
        let seg = seg.ok_or("MKA 檔頭不完整")?;
        let whole = seg.size.is_some_and(|n| n <= src.len.saturating_sub(seg.at));
        let mut f = Shape { seg: seg.at, whole, end: seg.end(src.len), found: Vec::new(), seeks: Vec::new(), next: seg.at, tail: None };
        f.walk(src, first + NEAR)?;
        // 目錄放不下時，會再指到另一個目錄
        for i in 0..64 {
            let Some((id, at)) = f.seeks.get(i).copied() else { break };
            if id == SEEK_HEAD && !f.found.iter().any(|x| x.0 == SEEK_HEAD && x.1 > at && x.1 - at <= 12) {
                if let Some(e) = Item::at(src, at)?.filter(|e| e.id == SEEK_HEAD) {
                    f.list(src, e)?;
                }
            }
        }
        Ok(f)
    }

    /// 從頭看到聲音開始的地方。超過 `near` 之後每一步都要多等一個來回，目錄有寫的就不再往下走。
    fn walk(&mut self, src: &mut Src, near: u64) -> R<()> {
        let (mut at, mut far) = (self.seg, 0);
        for _ in 0..1000 {
            self.next = at;
            if at >= self.end {
                break;
            }
            if at > near {
                let known = |id| self.found.iter().any(|x| x.0 == id) || self.seeks.iter().any(|x| x.0 == id);
                far += 1;
                if far > 32 || !self.seeks.is_empty() && known(INFO) && known(TRACKS) {
                    break;
                }
            }
            let Some(e) = Item::at(src, at)? else { break };
            // 只有最外層和聲音可以不寫長度
            if e.id == CLUSTER || e.size.is_none() {
                break;
            }
            let stop = e.end(self.end);
            match e.id {
                SEEK_HEAD => self.list(src, e)?,
                INFO | TRACKS | TAGS | ATTACHMENTS => self.found.push((e.id, e.at, stop - e.at)),
                _ => {}
            }
            at = stop;
        }
        Ok(())
    }

    fn list(&mut self, src: &mut Src, e: Item) -> R<()> {
        self.found.push((SEEK_HEAD, e.at, 0));
        let b = src.at(e.at, e.size.unwrap_or(0).min(16 << 10))?;
        for (_, s) in kids(&b).filter(|k| k.0 == 0x4dbb) {
            let (mut id, mut at) = (0, None);
            for (k, b) in kids(s) {
                match k {
                    0x53ab => id = number(b) as u32,
                    0x53ac => at = self.seg.checked_add(number(b)),
                    _ => {}
                }
            }
            if let (SEEK_HEAD | INFO | TRACKS | TAGS | ATTACHMENTS, Some(at)) = (id, at) {
                if self.seeks.len() < 64 && !self.seeks.contains(&(id, at)) {
                    self.seeks.push((id, at));
                }
            }
        }
        Ok(())
    }

    /// 這一種元素的內容在哪裡：走過時看到的，加上目錄寫的。
    fn places(&mut self, src: &mut Src, want: u32) -> R<Vec<(u64, u64)>> {
        let mut all: Vec<_> = self.found.iter().filter(|x| x.0 == want).map(|x| (x.1, x.2)).collect();
        let mut lost = !self.seeks.iter().any(|x| x.0 == want);
        for (_, at) in self.seeks.iter().filter(|x| x.0 == want).take(8) {
            match Item::at(src, *at)?.filter(|e| e.id == want && e.size.is_some()) {
                Some(e) if all.iter().any(|x| x.0 == e.at) => {}
                Some(e) => all.push((e.at, e.end(src.len) - e.at)),
                None => lost = true,
            }
        }
        // 沒有目錄（或寫錯、漏寫）時，標籤可能在最後面：只看檔尾一段，不把聲音走一遍
        if all.is_empty() && lost && want == TAGS {
            let (from, b) = self.tail(src, TAIL)?;
            for i in spots(b, TAGS) {
                let Some(e) = Item::parse(&b[i..]).filter(|e| e.size.is_some_and(|n| n > 0 && n <= b.len() as u64)) else { continue };
                // 聲音裡碰巧出現的幾個位元組，後面不會接著一筆標籤（或檢查碼）
                if Item::parse(&b[i + e.at as usize..]).is_some_and(|k| matches!(k.id, 0x7373 | 0xbf | 0xec)) {
                    all.push((*from + i as u64 + e.at, e.end((b.len() - i) as u64) - e.at));
                    break;
                }
            }
        }
        all.truncate(8);
        Ok(all)
    }

    fn tail(&mut self, src: &mut Src, n: u64) -> R<&(u64, Vec<u8>)> {
        let from = self.end.saturating_sub(n).max(self.seg);
        if self.tail.as_ref().is_none_or(|t| t.0 > from) {
            self.tail = Some((from, src.at(from, self.end.saturating_sub(from))?));
        }
        Ok(self.tail.get_or_insert_default())
    }

    fn info(&mut self, src: &mut Src) -> R<Info> {
        let mut r = Info { dur: 0.0, scale: 1e6, title: String::new() };
        let Some((at, size)) = self.places(src, INFO)?.first().copied() else { return Ok(r) };
        for (id, b) in kids(&src.at(at, size.min(MAX_BLOCK))?) {
            match id {
                0x2a_d7b1 if number(b) > 0 => r.scale = number(b) as f64,
                0x4489 => r.dur = float(b),
                0x7ba9 => r.title = text(b),
                _ => {}
            }
        }
        r.dur = Some(r.dur * r.scale / 1e9).filter(|d| *d > 0.0 && *d < 1e7).unwrap_or(0.0);
        Ok(r)
    }

    /// mpv 會播的那一條：標成「預設」的第一條，都沒有標就是第一條。強制（FlagForced）、語言、停用（FlagEnabled）mpv 都不看。
    fn track(&mut self, src: &mut Src) -> R<Option<Track>> {
        let (at, size) = self.places(src, TRACKS)?.first().copied().ok_or("MKA 裡沒有音軌的說明")?;
        let b = src.at(at, size.min(MAX_BLOCK))?;
        let mut pick: Option<Track> = None;
        for t in kids(&b).filter(|k| k.0 == 0xae).take(1000).filter_map(|k| Track::new(k.1)) {
            if pick.as_ref().is_none_or(|p| t.first && !p.first) {
                pick = Some(t);
            }
        }
        Ok(pick)
    }

    fn texts(&mut self, src: &mut Src, track: Option<&Track>, info: &Info) -> R<Raw> {
        let (mut list, mut left) = (Vec::new(), MAX_BLOCK);
        for (at, size) in self.places(src, TAGS)? {
            let n = size.min(left);
            // 在檔尾那一段裡找到的，不必再讀一次
            let had = self.tail.as_ref().and_then(|(from, b)| b.get(at.checked_sub(*from)? as usize..)?.get(..n as usize));
            list.push(match had {
                Some(b) => b.to_vec(),
                None => src.at(at, n)?,
            });
            left -= size.min(left);
        }
        let mut raw = tags(&list, track.map_or(0, |t| t.uid));
        let missing = |raw: &Raw, k| raw.get(k).is_none_or(|v| clean(v).is_empty());
        // mkvmerge 收 FLAC 時不轉換標籤，原本的註解還留在解碼設定裡
        if let Some(t) = track.filter(|t| t.codec == "A_FLAC" && !loose::has_text(&raw)) {
            for (k, v) in vorbis::flac_texts(&mut Src::memory(t.private.clone()), 4).unwrap_or_default() {
                raw.entry(k).or_insert(v);
            }
        }
        if missing(&raw, "title") {
            // 音軌的名稱常常是「Stereo」這種說明；從 Ogg、Opus 換來的才是歌名，那種檔案會把演出者也寫在音軌上
            let named = track.filter(|t| t.uid != 0 && !missing(&raw, "artist") && list.iter().any(|b| own(b, t.uid)));
            let name = [Some(&info.title), named.map(|t| &t.name)].into_iter().flatten().find(|s| !s.trim().is_empty());
            raw.extend(name.map(|s| ("title", vec![s.clone()])));
        }
        Ok(raw)
    }

    /// 這條音軌的第一格聲音，最多前面 32 KB。檔頭寫不清楚的才需要看。
    fn first(&self, src: &mut Src, t: &Track) -> R<Option<Vec<u8>>> {
        let mut at = self.next;
        for _ in 0..16 {
            let Some(e) = Item::at(src, at)?.filter(|_| at < self.end) else { break };
            if e.id == CLUSTER {
                let b = src.at(e.at, 32 << 10)?;
                return Ok(kids(&b).take(1000).filter_map(|(id, k)| match id {
                    0xa3 => Some(k),
                    0xa0 => kids(k).find(|x| x.0 == 0xa1).map(|x| x.1),
                    _ => None,
                }).find_map(|k| Some(t.frame(k)?.1.to_vec())));
            }
            at = e.end(self.end);
        }
        Ok(None)
    }

    /// 沒有寫長度的（邊錄邊寫）：看最後一塊聲音的時間。
    fn last(&mut self, src: &mut Src, t: &Track, scale: f64) -> R<f64> {
        for n in [TAIL, MAX_BLOCK] {
            let (_, b) = self.tail(src, n)?;
            let end = spots(b, CLUSTER).rev().take(16).find_map(|i| finish(&b[i..], t));
            if let Some((end, step)) = end {
                let end = end as f64 * scale / 1e9 + step.unwrap_or(t.step as f64 / 1e9);
                return Ok(if end.is_finite() { end } else { 0.0 });
            }
            if self.tail.as_ref().is_some_and(|t| t.0 <= self.seg) {
                break;
            }
        }
        Ok(0.0)
    }
}

/// 這個四個位元組的代號出現在哪裡。
fn spots(b: &[u8], id: u32) -> impl DoubleEndedIterator<Item = usize> + '_ {
    b.windows(4).enumerate().filter(move |w| w.1 == id.to_be_bytes()).map(|w| w.0)
}

/// 一塊聲音裡這條音軌在哪個時間結束（格），以及還要再加幾秒。
fn finish(b: &[u8], t: &Track) -> Option<(u64, Option<f64>)> {
    let e = Item::parse(b).filter(|e| e.id == CLUSTER)?;
    let body = b.get(e.at as usize..e.end(b.len() as u64) as usize)?;
    let (mut base, mut times, mut long) = (None, Vec::new(), 0);
    // 一塊通常只有幾秒，幾百格；太多的是壞檔
    for (id, k) in kids(body).take(20_000) {
        let (block, more) = match id {
            0xe7 => {
                base = Some(number(k));
                continue;
            }
            0xa3 => (Some(k), 0),
            0xa0 => (kids(k).find(|x| x.0 == 0xa1).map(|x| x.1), kids(k).find(|x| x.0 == 0x9b).map_or(0, |x| number(x.1))),
            // 沒寫長度的一塊，到下一個最外層的元素為止
            _ if id > 0xff_ffff => break,
            _ => continue,
        };
        let Some((rel, _)) = block.and_then(|b| t.frame(b)) else { continue };
        times.push(base?.saturating_add_signed(rel));
        long = more;
    }
    let last = *times.iter().max()?;
    // 最後一格有多長：自己寫的、音軌寫的、和前一格的間隔
    if long > 0 {
        return Some((last.saturating_add(long), Some(0.0)));
    }
    let before = times.iter().filter(|x| **x < last).max().filter(|_| t.step == 0);
    Some((last.saturating_add(before.map_or(0, |b| last - b)), before.map(|_| 0.0)))
}

/// 一條音軌。
#[derive(Default)]
struct Track {
    number: u64,
    uid: u64,
    /// 標成「預設」
    first: bool,
    name: String,
    codec: String,
    /// 解碼設定
    private: Vec<u8>,
    /// 一格是幾奈秒，沒寫時是 0
    step: u64,
    rate: f64,
    out: f64,
    channels: u64,
    depth: u64,
    /// 聲音外面再包了一層（壓縮、去掉重複的開頭）
    packed: bool,
    secret: bool,
    /// 包的方法 FFmpeg 解不開
    odd: bool,
}

impl Track {
    /// 不是聲音的是 None。哪些不算和 FFmpeg 相同，才不會和 mpv 數的不一樣。
    fn new(b: &[u8]) -> Option<Self> {
        let mut t = Track { first: true, rate: 8000.0, channels: 1, ..Default::default() };
        let (mut kind, mut layers, mut hidden) = (0, 0, false);
        for (id, b) in kids(b) {
            match id {
                0xd7 => t.number = number(b),
                0x73c5 => t.uid = number(b),
                0x83 => kind = number(b),
                // 內容是空的代表預設值，也就是 1
                0x88 => t.first = b.is_empty() || number(b) != 0,
                0x536e => t.name = text(b),
                0x86 => t.codec = text(b),
                0x63a2 => t.private = b.to_vec(),
                0x23_e383 => t.step = number(b),
                0xe1 => for (id, b) in kids(b) {
                    match id {
                        0xb5 => t.rate = float(b),
                        0x78b5 => t.out = float(b),
                        0x9f => t.channels = number(b),
                        0x6264 => t.depth = number(b),
                        _ => {}
                    }
                },
                0x6d80 => for (_, b) in kids(b).filter(|k| k.0 == 0x6240) {
                    layers += 1;
                    let get = |id| kids(b).find(|k| k.0 == id).map(|k| k.1);
                    t.packed = true;
                    t.secret |= get(0x5033).is_some_and(|b| number(b) != 0) || get(0x5035).is_some();
                    t.odd |= get(0x5034).and_then(|b| kids(b).find(|k| k.0 == 0x4254)).is_some_and(|k| number(k.1) > 3);
                    hidden |= get(0x5032).is_some_and(|b| number(b) & 2 != 0);
                },
                _ => {}
            }
        }
        t.odd |= layers > 1;
        if hidden {
            t.private.clear();
        }
        let broken = t.codec.starts_with("A_TTA1") && t.channels.max(t.depth) > 0xffff;
        (kind == 2 && t.codec.starts_with('A') && !broken).then_some(t)
    }

    fn locked(&self) -> Option<&'static str> {
        match self.coding() {
            _ if self.secret => Some(SECRET),
            Some(_) if !self.odd => None,
            _ => Some(FOREIGN),
        }
    }

    /// `player.rs` 的允許清單裡有沒有這種聲音，有的話是不是無損。名稱比開頭就好，和 FFmpeg 的對照表相同。
    fn coding(&self) -> Option<bool> {
        const KNOWN: [(&str, bool); 18] = [
            ("A_AAC", false), ("A_AC3", false), ("A_ALAC", true), ("A_DTS", false), ("A_EAC3", false), ("A_FLAC", true),
            ("A_MLP", true), ("A_MPEG/L1", false), ("A_MPEG/L2", false), ("A_MPEG/L3", false), ("A_OPUS", false), ("A_PCM/FLOAT/IEEE", true),
            ("A_PCM/INT/BIG", true), ("A_PCM/INT/LIT", true), ("A_TRUEHD", true), ("A_TTA1", true), ("A_VORBIS", false), ("A_WAVPACK4", true),
        ];
        if self.codec == "A_MS/ACM" {
            return self.wave().and_then(|(tag, bits)| asf::known(tag, bits));
        }
        // QuickTime 的聲音種類寫在另一套格式裡，看不出來的交給 mpv 判斷
        if self.codec == "A_QUICKTIME" {
            return Some(false);
        }
        KNOWN.iter().find(|k| self.codec.starts_with(k.0)).map(|k| k.1)
    }

    /// 從 AVI、WAV 換來的：設定是 WAVEFORMATEX。（種類, 位元數）
    fn wave(&self) -> Option<(u16, u16)> {
        let p = &self.private;
        let (tag, bits) = (le16(p, 0).ok().filter(|_| p.len() >= 14)?, le16(p, 14).unwrap_or(8));
        Some((if tag == 0xfffe { le16(p, 24).ok()? } else { tag }, bits))
    }

    fn sound(&self, src: &mut Src, f: &Shape, dur: f64) -> R<Sound> {
        let p = &self.private;
        let hz = |x: f64| if (1.0..=1e8).contains(&x) { x.round() as u32 } else { 0 };
        let lossless = self.coding() == Some(true);
        let mut s = Sound {
            codec: if lossless { Codec::MkaLossless } else { Codec::Mka },
            rate: if hz(self.out) > 0 { hz(self.out) } else { hz(self.rate) },
            bits: if lossless { self.depth.min(64) as u32 } else { 0 },
            channels: self.channels.min(255) as u32,
            ..Default::default()
        };
        match &self.codec[..] {
            // 有些檔案寫的是編碼前的取樣率
            c if c.starts_with("A_OPUS") => s.rate = 48000,
            c if c.starts_with("A_AAC") => if let Ok((rate, stereo)) = aac(p) {
                s.rate = if rate > 0 { rate } else { s.rate };
                s.channels = if stereo && s.channels == 1 { 2 } else { s.channels };
            },
            "A_MS/ACM" => {
                let (tag, bits) = self.wave().unwrap_or_default();
                s.float = tag == 3;
                s.bits = if lossless { u32::from(bits).div_ceil(8) * 8 } else { 0 };
            }
            c if c.starts_with("A_PCM/FLOAT") => (s.float, s.bits) = (true, if s.bits == 64 { 64 } else { 32 }),
            c if c.starts_with("A_PCM/INT") => s.bits = if matches!(s.bits, 8 | 24 | 32) { s.bits } else { 16 },
            c if c.starts_with("A_ALAC") && p.len() >= 24 => s.bits = p[5].into(),
            c if c.starts_with("A_FLAC") && p.len() >= 42 => {
                let (rate, bits, n) = vorbis::stream_info(&p[8..42])?;
                (s.rate, s.bits, s.channels) = (rate as u32, bits as u32, u32::from(p[20] >> 1 & 7) + 1);
                // 剪過、接過的檔案，這裡還是原本那首的長度；和外殼寫的對得起來才算。最短的一格有 16 個取樣，外殼只準到千分之一秒
                s.frames = Some(n).filter(|n| *n > 0 && f.whole && (*n as f64 / rate as f64 - dur).abs() < 0.002);
            }
            // 浮點還是整數只寫在每一塊聲音的開頭
            c if c.starts_with("A_WAVPACK4") && matches!(s.bits, 0 | 32) && !self.packed => {
                // 前面是這一塊有幾個取樣
                if let Some(flags) = f.first(src, self)?.and_then(|b| le32(&b, 4).ok()) {
                    s.float = flags & 0x80 != 0;
                    s.bits = ((flags & 3) + 1) * 8;
                }
            }
            // TrueHD 沒有寫位元數，一律解成 24；MLP 寫在同步碼後面
            c if c.starts_with("A_TRUEHD") => s.bits = 24,
            c if c.starts_with("A_MLP") => s.bits = f.first(src, self)?.as_deref().and_then(mlp).unwrap_or(24),
            // DTS 的無損（DTS-HD MA）和一般的用同一個代號，看第一格才知道
            c if c.starts_with("A_DTS") => if let Some((rate, bits, channels)) = f.first(src, self)?.as_deref().and_then(master) {
                s = Sound { codec: Codec::MkaLossless, bits, ..s };
                (s.rate, s.channels) = (if rate > 0 { rate } else { s.rate }, if channels > 0 { channels } else { s.channels });
            },
            _ => {}
        }
        Ok(s)
    }

    /// 一塊聲音是這條音軌的話：在這一群裡的時間（格）與內容。
    fn frame<'a>(&self, b: &'a [u8]) -> Option<(i64, &'a [u8])> {
        let n = b.first()?.leading_zeros() as usize + 1;
        if n > 4 || number(b.get(..n)?) & ((1 << (7 * n)) - 1) != self.number {
            return None;
        }
        // 好幾格包在一起時，前面還有一段寫每一格多長；跳過它才是第一格
        let (lace, mut at) = (*b.get(n + 2)? >> 1 & 3, n + 3);
        if lace > 0 {
            let count = *b.get(at)?;
            at += 1;
            for _ in 0..if lace == 2 { 0 } else { count } {
                match lace {
                    1 => while { at += 1; *b.get(at - 1)? == 255 } {},
                    _ => at += b.get(at)?.leading_zeros() as usize + 1,
                }
            }
        }
        Some((i64::from(be16(b, n).ok()? as i16), b.get(at..)?))
    }
}

/// MLP 的位元數。兩組聲道可以不同，取大的。
fn mlp(b: &[u8]) -> Option<u32> {
    let i = b.windows(4).take(256).position(|w| w == [0xf8, 0x72, 0x6f, 0xbb])?;
    let bits = |x| [16, 20, 24].get(usize::from(x)).copied().unwrap_or(0);
    let x = *b.get(i + 4)?;
    Some(bits(x >> 4).max(bits(x & 15))).filter(|n| *n > 0)
}

/// 這一格 DTS 帶著無損的那一層時：取樣率、位元數、聲道數。帶著卻沒寫規格的，照 24 位元。
fn master(b: &[u8]) -> Option<(u32, u32, u32)> {
    let find = |b: &[u8], sync: u32| b.windows(4).position(|w| w == sync.to_be_bytes());
    let b = &b[find(b, 0x6458_2025)?..];
    find(b, 0x41a2_9547)?;
    Some(asset(&b[4..]).unwrap_or((0, 24, 0)))
}

/// 延伸資料的說明，欄位順序同 FFmpeg 的 `dca_exss.c`。
fn asset(b: &[u8]) -> R<(u32, u32, u32)> {
    const RATES: [u32; 16] = [8000, 16000, 32000, 64000, 128_000, 22050, 44100, 88200, 176_400, 352_800, 12000, 24000, 48000, 96000, 192_000, 384_000];
    let mut b = Bits::new(b);
    b.get(8)?;
    let index = b.get(2)?;
    let wide = 4 * b.get(1)? as usize;
    b.get(8 + wide)?;
    b.get(16 + wide)?;
    if b.get(1)? == 0 {
        return fail("沒有寫規格");
    }
    b.get(5)?;
    if b.get(1)? == 1 {
        b.get(36)?;
    }
    if b.get(6)? != 0 {
        return fail("不只一組聲音");
    }
    let active = b.get(index as usize + 1)?.count_ones() as usize;
    b.get(active * 8)?;
    if b.get(1)? == 1 {
        b.get(2)?;
        let n = (b.get(2)? as usize + 1) * 4;
        for _ in 0..=b.get(2)? {
            b.get(n)?;
        }
    }
    b.get(16 + wide)?;
    b.get(9 + 3)?;
    if b.get(1)? == 1 {
        b.get(4)?;
    }
    if b.get(1)? == 1 {
        b.get(24)?;
    }
    if b.get(1)? == 1 {
        for _ in 0..=b.get(10)? {
            b.get(8)?;
        }
    }
    let bits = b.get(5)? + 1;
    let rate = RATES[b.get(4)? as usize];
    Ok((rate, bits, b.get(8)? + 1))
}

/// AAC 的設定：解碼出來的取樣率（SBR 會變兩倍），以及是不是把單聲道變成立體聲（PS）。沒有明講 SBR 的看不出來。
fn aac(p: &[u8]) -> R<(u32, bool)> {
    const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    let hz = |b: &mut Bits| match b.get(4)? {
        15 => b.get(24),
        i => Ok(RATES.get(i as usize).copied().unwrap_or(0)),
    };
    let mut b = Bits::new(p.get(..p.len().min(64)).unwrap_or_default());
    let kind = b.get(5)?;
    if kind == 31 {
        b.get(6)?;
    }
    let mut rate = hz(&mut b)?;
    b.get(4)?;
    if matches!(kind, 5 | 29) {
        return Ok((hz(&mut b)?, kind == 29));
    }
    let mut stereo = false;
    // 後面補上的說明；FFmpeg 也是一個位元一個位元往後找
    while b.left() > 15 {
        let from = b.pos;
        if b.get(11)? == 0x2b7 {
            if b.get(5)? == 5 && b.get(1)? == 1 {
                rate = hz(&mut b)?;
                stereo = b.left() >= 12 && b.get(11)? == 0x548 && b.get(1)? == 1;
            }
            break;
        }
        b.pos = from + 1;
    }
    Ok((rate, stereo))
}

/// 名稱（去掉底線與空白的大寫）換成 `vorbis::MAP` 的寫法；同一欄有好幾種寫法時，數字小的優先。
const NAMES: [(&str, &str, u8); 49] = [
    ("TITLE", "title", 0), ("ALBUM", "album", 0), ("ALBUMARTIST", "albumartist", 0),
    ("ARTIST", "artist", 0), ("LEADPERFORMER", "artist", 1), ("PERFORMER", "artist", 2), ("ACCOMPANIMENT", "artist", 3),
    ("COMPOSER", "composer", 0), ("LYRICIST", "lyricist", 0), ("WRITER", "lyricist", 1), ("ARRANGER", "arranger", 0),
    ("PARTNUMBER", "track", 0), ("TRACKNUMBER", "track", 1), ("TRACK", "track", 2), ("DISCNUMBER", "disc", 0), ("DISC", "disc", 1),
    ("GENRE", "genre", 0), ("LABEL", "label", 0), ("PUBLISHER", "label", 1), ("ORGANIZATION", "label", 2),
    ("ISRC", "isrc", 0), ("COPYRIGHT", "copyright", 0), ("CATALOGNUMBER", "catalognumber", 0),
    ("ORIGINALYEAR", "date", 0), ("ORIGYEAR", "date", 0), ("DATE", "date", 1), ("DATERECORDED", "date", 2), ("DATERELEASED", "date", 3), ("YEAR", "date", 4),
    ("MUSICBRAINZALBUMID", "musicbrainz_albumid", 0), ("MUSICBRAINZARTISTID", "musicbrainz_artistid", 0), ("MUSICBRAINZTRACKID", "musicbrainz_trackid", 0),
    ("LYRICS", "lyrics", 0), ("UNSYNCEDLYRICS", "lyrics", 1), ("CUESHEET", "cuesheet", 0),
    ("REPLAYGAINTRACKGAIN", "replaygain_track_gain", 0), ("REPLAYGAINTRACKPEAK", "replaygain_track_peak", 0),
    ("REPLAYGAINALBUMGAIN", "replaygain_album_gain", 0), ("REPLAYGAINALBUMPEAK", "replaygain_album_peak", 0),
    ("REPLAYGAINGAIN", "replaygain_track_gain", 1), ("REPLAYGAINPEAK", "replaygain_track_peak", 1),
    ("R128TRACKGAIN", "r128_track_gain", 0), ("R128ALBUMGAIN", "r128_album_gain", 0),
    ("TITLESORT", "titlesort", 0), ("ARTISTSORT", "artistsort", 0), ("ALBUMSORT", "albumsort", 0),
    ("ALBUMARTISTSORT", "albumartistsort", 0), ("COMPOSERSORT", "composersort", 0), ("SETPART", "disc", 2),
];

/// 寫在專輯那一層時意思不同的名稱。
const UPPER: [(&str, &str); 8] = [
    ("title", "album"), ("artist", "albumartist"), ("track", "disc"), ("titlesort", "albumsort"), ("artistsort", "albumartistsort"),
    ("replaygain_track_gain", "replaygain_album_gain"), ("replaygain_track_peak", "replaygain_album_peak"),
    ("r128_track_gain", "r128_album_gain"),
];

/// 一筆 Tag：在哪一層、是給誰的、裡面有什麼。
struct Tag<'a> {
    /// 50 是專輯、40 是其中一片、30 是一首；沒寫的是 None
    level: Option<u64>,
    tracks: Vec<u64>,
    /// 給某一章或某個附件的
    part: bool,
    items: Vec<Simple<'a>>,
}

struct Simple<'a> {
    name: String,
    value: &'a [u8],
    sort: Option<&'a [u8]>,
    /// 同一欄有好幾種語言時，主要的那一種
    main: bool,
}

/// 沒寫層級的照規定是專輯，但 ffmpeg 一律不寫，內容其實是一首的。
fn tag(b: &[u8]) -> Tag<'_> {
    let mut t = Tag { level: None, tracks: Vec::new(), part: false, items: Vec::new() };
    for (id, b) in kids(b) {
        match id {
            0x63c0 => for (id, b) in kids(b) {
                match id {
                    0x68ca => t.level = Some(number(b)),
                    0x63ca if t.level.is_none() && matches!(&text(b)[..], "ALBUM" | "OPERA" | "CONCERT") => t.level = Some(50),
                    // 0 代表全部
                    0x63c5 if number(b) > 0 && t.tracks.len() < 100 => t.tracks.push(number(b)),
                    0x63c4 | 0x63c6 => t.part |= number(b) > 0,
                    _ => {}
                }
            },
            0x67c8 if t.items.len() < 10_000 => t.items.extend(simple(b)),
            _ => {}
        }
    }
    t
}

fn simple(b: &[u8]) -> Option<Simple<'_>> {
    let (mut name, mut value, mut sort, mut main) = (None, None, None, true);
    for (id, b) in kids(b) {
        match id {
            0x45a3 => name = Some(text(b).to_uppercase()),
            0x4487 => value = Some(b),
            0x4484 => main = b.is_empty() || number(b) != 0,
            // 掛在下面的另一筆；只要排序用的寫法
            0x67c8 if kids(b).any(|k| k.0 == 0x45a3 && k.1.eq_ignore_ascii_case(b"SORT_WITH")) => sort = kids(b).find(|k| k.0 == 0x4487).map(|k| k.1),
            _ => {}
        }
    }
    Some(Simple { name: name?, value: value?, sort, main })
}

/// 這條音軌自己有沒有寫演出者或專輯。
fn own(b: &[u8], uid: u64) -> bool {
    kids(b).filter(|k| k.0 == 0x7373).map(|k| tag(k.1)).any(|t| t.tracks.contains(&uid) && t.items.iter().any(|s| matches!(&s.name[..], "ARTIST" | "ALBUM")))
}

/// 每一欄取層級最近、寫法最正式的那幾個值。
fn tags(list: &[Vec<u8>], uid: u64) -> Raw {
    let all: Vec<Tag> = list.iter().flat_map(|b| kids(b)).filter(|k| k.0 == 0x7373).take(10_000).map(|k| tag(k.1)).collect();
    let has = |t: &Tag, names: &[&str]| t.items.iter().any(|s| names.contains(&&s.name[..]));
    // 有寫「一首」這一層的檔案，沒寫層級的就真的是專輯
    let layered = all.iter().any(|t| t.level == Some(30) && has(t, &["TITLE", "ARTIST", "PART_NUMBER"]) && !has(t, &["ALBUM"]));
    let mut low: HashMap<&'static str, (u16, Vec<String>)> = HashMap::new();
    for t in all.iter().filter(|t| !t.part && (t.tracks.is_empty() || t.tracks.contains(&uid))) {
        // 專輯那一層的專輯名稱叫 TITLE；另外寫了 ALBUM 的，是照一般音樂檔的寫法
        let flat = has(t, &["ALBUM", "ALBUM_ARTIST", "ALBUMARTIST"]);
        let level = t.level.unwrap_or(if layered { 50 } else { 30 });
        let level = if flat && level == 50 { 30 } else { level };
        for s in &t.items {
            // ffmpeg 轉存有寫層級的檔案時，會把層級寫進名稱：ALBUM/TITLE
            let (level, name) = match s.name.split_once('/') {
                Some(("ALBUM", n)) => (50, n),
                Some(("TRACK" | "SONG", n)) => (30, n),
                Some(_) => continue,
                None => (level, &s.name[..]),
            };
            let plain: String = name.chars().filter(|c| !matches!(c, '_' | ' ' | '-')).collect();
            let Some((_, key, order)) = NAMES.iter().find(|n| n.0 == plain) else { continue };
            // 越近的層級越優先；整個檔案的比單一音軌的優先，因為編輯標籤的軟體改的是前者
            let far = match level {
                30..=39 => 0,
                40..=49 => 2,
                50..=59 => 3,
                60.. => 4,
                // 一首裡面的樂章
                _ => continue,
            } * 40 + if t.level.is_none() { 20 } else { 0 } + if t.tracks.is_empty() { 0 } else { 10 };
            let mut put = |key: &'static str, value: &[u8]| {
                let value = text(value);
                let rank = far + u16::from(*order) * 2 + u16::from(!s.main);
                if value.trim().is_empty() || low.get(key).is_some_and(|x| x.0 < rank) {
                    return;
                }
                let x = low.entry(key).or_insert((rank, Vec::new()));
                if x.0 > rank {
                    *x = (rank, Vec::new());
                }
                if x.1.len() < 64 && !x.1.contains(&value) {
                    x.1.push(value);
                }
            };
            let up = |key: &'static str| UPPER.iter().find(|u| u.0 == key).map_or(key, |u| u.1);
            let key = match level {
                30..=39 => key,
                // 一片裡的名稱是那一片的，不是歌名；編號是第幾片
                40..=49 if *key == "title" => continue,
                40..=49 if *key == "track" => "disc",
                40..=49 => key,
                60.. if *key == "track" => continue,
                _ => up(key),
            };
            put(key, s.value);
            // 專輯的演出者也是每一首的演出者，除非那一首另外寫了
            if key == "albumartist" && level >= 50 {
                put("artist", s.value);
            }
            let sorts = [("title", "titlesort"), ("album", "albumsort"), ("artist", "artistsort"), ("albumartist", "albumartistsort"), ("composer", "composersort")];
            if let (Some(v), Some(k)) = (s.sort, sorts.iter().find(|k| k.0 == key)) {
                put(k.1, v);
            }
        }
    }
    vorbis::pick(low.into_iter().map(|(k, v)| (k.to_string(), v.1)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let id = id.to_be_bytes();
        let mut v = id[id.iter().position(|b| *b != 0).unwrap()..].to_vec();
        v.extend((1u64 << 56 | body.len() as u64).to_be_bytes());
        v.extend(body);
        v
    }

    fn uint(id: u32, n: u64) -> Vec<u8> {
        el(id, &n.to_be_bytes())
    }

    fn real(id: u32, x: f64) -> Vec<u8> {
        el(id, &x.to_be_bytes())
    }

    fn sound_of(rate: f64, out: f64, channels: u64, depth: u64) -> Vec<u8> {
        el(0xe1, &[real(0xb5, rate), if out > 0.0 { real(0x78b5, out) } else { Vec::new() }, uint(0x9f, channels), uint(0x6264, depth)].concat())
    }

    /// 音軌：編號（UID 是編號加 100）、編碼、解碼設定，其他的接在後面。
    fn track(n: u64, codec: &str, private: &[u8], more: &[Vec<u8>]) -> Vec<u8> {
        el(0xae, &[uint(0xd7, n), uint(0x73c5, n + 100), uint(0x83, 2), el(0x86, codec.as_bytes()), el(0x63a2, private), more.concat()].concat())
    }

    fn info(secs: f64) -> Vec<u8> {
        el(INFO, &[uint(0x2a_d7b1, 1_000_000), real(0x4489, secs * 1000.0)].concat())
    }

    fn cluster(base: u64, blocks: &[&[u8]]) -> Vec<u8> {
        let all = blocks.iter().enumerate().flat_map(|(i, b)| el(0xa3, &[&[0x81, 0, (i * 20) as u8, 0x80][..], b].concat())).collect::<Vec<_>>();
        el(CLUSTER, &[uint(0xe7, base), all].concat())
    }

    fn head(kind: &str) -> Vec<u8> {
        el(EBML, &el(0x4282, kind.as_bytes()))
    }

    fn file(parts: &[Vec<u8>]) -> Vec<u8> {
        [head("matroska"), el(SEGMENT, &parts.concat())].concat()
    }

    /// 同上，前面加上目錄。
    fn listed(parts: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let entry = |id: u32, at: u64| el(0x4dbb, &[el(0x53ab, &id.to_be_bytes()), uint(0x53ac, at)].concat());
        let size = el(SEEK_HEAD, &parts.iter().flat_map(|p| entry(p.0, 0)).collect::<Vec<_>>()).len() as u64;
        let (mut at, mut list) = (size, Vec::new());
        for (id, p) in parts {
            list.extend(entry(*id, at));
            at += p.len() as u64;
        }
        file(&[vec![el(SEEK_HEAD, &list)], parts.iter().map(|p| p.1.clone()).collect()].concat())
    }

    /// 一筆標籤：層級（0 是沒寫）、給哪一條音軌、給哪一章。
    fn tag_of(level: u64, track: u64, chapter: u64, items: &[(&str, &str)]) -> Vec<u8> {
        let to = [(0x68ca, level), (0x63c5, track), (0x63c4, chapter)].iter().filter(|x| x.1 > 0).flat_map(|x| uint(x.0, x.1)).collect::<Vec<_>>();
        let all = items.iter().flat_map(|(k, v)| el(0x67c8, &[el(0x45a3, k.as_bytes()), el(0x4487, v.as_bytes())].concat())).collect::<Vec<_>>();
        el(0x7373, &[el(0x63c0, &to), all].concat())
    }

    fn pcm() -> Vec<u8> {
        track(1, "A_PCM/INT/LIT", b"", &[sound_of(44100.0, 0.0, 2, 24)])
    }

    fn with(tags: &[Vec<u8>]) -> Vec<u8> {
        file(&[info(3.0), el(TRACKS, &pcm()), el(TAGS, &tags.concat()), cluster(0, &[b"x"])])
    }

    fn src(b: &[u8]) -> Src {
        Src::memory(b.to_vec())
    }

    fn raw(b: &[u8]) -> Raw {
        read(&mut src(b), 0).unwrap().raw
    }

    #[track_caller]
    fn same(raw: &Raw, want: &[(&str, &[&str])]) {
        let mut got: Vec<_> = raw.iter().map(|(k, v)| (*k, v.iter().map(String::as_str).collect::<Vec<_>>())).collect();
        got.sort();
        let mut want: Vec<_> = want.iter().map(|(k, v)| (*k, v.to_vec())).collect();
        want.sort();
        assert_eq!(got, want);
    }

    /// 只有一條音軌的檔案。
    fn one(codec: &str, private: &[u8], more: &[Vec<u8>], secs: f64, blocks: &[&[u8]]) -> Vec<u8> {
        file(&[info(secs), el(TRACKS, &track(1, codec, private, more)), cluster(0, blocks)])
    }

    fn flac(n: u64, more: &[u8]) -> Vec<u8> {
        let mut v = b"fLaC\0\0\0\x22\x10\0\x10\0\0\0\0\0\0\0".to_vec();
        v.extend((48000u64 << 44 | 1 << 41 | 23 << 36 | n).to_be_bytes());
        v.extend([0; 16]);
        v.extend(more);
        v
    }

    /// mkvmerge 把好幾格 WavPack 包在一起：要跳過寫長度的那一段，位元數才讀得對。
    #[test]
    fn laced() {
        let t = Track { number: 1, ..Default::default() };
        let of = |flags: u8, head: &[u8]| t.frame(&[&[0x81, 0, 0, flags][..], head, b"abc"].concat()).unwrap().1.to_vec();
        for (flags, head) in [(0x80, &[][..]), (0x84, &[1]), (0x82, &[2, 255, 3, 4]), (0x86, &[2, 0x81, 0x40, 1])] {
            assert_eq!(of(flags, head), b"abc", "{flags:x}");
        }
        assert!(t.frame(&[0x81, 0, 0, 0x82, 9, 255]).is_none());
    }

    /// 有目錄，卻漏寫了檔尾的標籤在哪裡。
    #[test]
    fn unlisted_tags() {
        let end = [cluster(0, &[b"x"]), el(TAGS, &tag_of(30, 0, 0, &[("TITLE", "歌")]))].concat();
        let b = listed(&[(INFO, info(3.0)), (TRACKS, el(TRACKS, &pcm())), (CLUSTER, end)]);
        assert_eq!(read(&mut src(&b), 0).unwrap().raw["title"], ["歌"]);
    }

    /// 專輯和單曲都叫 TITLE、ARTIST，靠層級分。
    #[test]
    fn layers() {
        let sort = el(0x67c8, &[el(0x45a3, b"ARTIST"), el(0x4487, "甲".as_bytes()), el(0x67c8, &[el(0x45a3, b"SORT_WITH"), el(0x4487, b"jia")].concat())].concat());
        let song = el(0x7373, &[el(0x63c0, &uint(0x68ca, 30)), sort].concat());
        let b = with(&[
            tag_of(50, 0, 0, &[("TITLE", "專輯"), ("ARTIST", "樂團"), ("PART_NUMBER", "2"), ("TOTAL_PARTS", "9"), ("DATE_RELEASED", "2003"), ("REPLAYGAIN_GAIN", "-3 dB"), ("CATALOG_NUMBER", "C1"), ("GENRE", "整張的")]),
            tag_of(30, 0, 0, &[("TITLE", "歌"), ("ARTIST", "乙"), ("PART_NUMBER", "3/9"), ("REPLAYGAIN_GAIN", "-1 dB"), ("REPLAYGAIN_PEAK", "0.5"), ("GENRE", "這首的"), ("PUBLISHER", "後"), ("LABEL", "先"), ("LYRICS", "一\n二")]),
            song,
            tag_of(20, 0, 0, &[("TITLE", "樂章"), ("PART_NUMBER", "7")]),
            tag_of(30, 999, 0, &[("TITLE", "別條音軌"), ("COMPOSER", "別人")]),
            tag_of(30, 0, 5, &[("TITLE", "某一章"), ("LYRICIST", "別人")]),
        ]);
        same(&raw(&b), &[("title", &["歌"]), ("album", &["專輯"]), ("albumartist", &["樂團"]), ("artist", &["乙", "甲"]), ("artist_sort", &["jia"]), ("track", &["3/9"]), ("disc", &["2"]),
            ("date", &["2003"]), ("rg_album", &["-3 dB"]), ("rg_track", &["-1 dB"]), ("rg_track_peak", &["0.5"]), ("catalog", &["C1"]), ("genre", &["這首的"]), ("label", &["先"]), ("lyrics", &["一\n二"])]);
        assert_eq!(texts(&mut src(&b), 0).unwrap(), raw(&b));
        // 只有專輯那一層：每一首的演出者也是他；整軌一張的，歌名不能拿專輯名稱來用
        same(&raw(&with(&[tag_of(0, 0, 0, &[("TITLE", "整張"), ("ARTIST", "樂團")]), tag_of(30, 0, 5, &[("TITLE", "第一章")])])), &[("album", &["整張"]), ("albumartist", &["樂團"]), ("artist", &["樂團"])]);
        // 一套好幾張時，40 是其中一片
        same(&raw(&with(&[tag_of(40, 0, 0, &[("TITLE", "第二片"), ("PART_NUMBER", "2")]), tag_of(50, 0, 0, &[("TITLE", "整套"), ("PART_NUMBER", "1")])])), &[("album", &["整套"]), ("disc", &["2"])]);
    }

    /// ffmpeg 不寫層級，名稱照一般音樂檔；歌名寫在別的地方。
    #[test]
    fn flat() {
        let title = |s: &str| el(INFO, &el(0x7ba9, s.as_bytes()));
        let tags = |uid| el(TAGS, &tag_of(0, uid, 0, &[("ARTIST", "人"), ("ALBUM", "輯"), ("ALBUM_ARTIST", "團"), ("PART_NUMBER", "3"), ("DISC", "2/2"), ("DATE", "2001"), ("CUESHEET", "TRACK 01 AUDIO"), ("BPS", "9"), ("MUSICBRAINZ_ALBUMID", "m")]));
        let want: [(&str, &[&str]); 9] = [("title", &["歌"]), ("artist", &["人"]), ("album", &["輯"]), ("albumartist", &["團"]), ("track", &["3"]), ("disc", &["2/2"]), ("date", &["2001"]), ("cuesheet", &["TRACK 01 AUDIO"]), ("mb_album", &["m"])];
        same(&raw(&file(&[title("歌"), el(TRACKS, &pcm()), tags(0)])), &want);
        // 從 Ogg 換來的：標籤在音軌上，歌名是音軌的名稱
        let named = track(1, "A_VORBIS", b"", &[el(0x536e, "歌".as_bytes())]);
        same(&raw(&file(&[title(""), el(TRACKS, &named), tags(101)])), &want);
        // 沒有寫演出者的，音軌名稱多半是「Stereo」這種說明
        same(&raw(&file(&[el(TRACKS, &named)])), &[]);
        // 轉存有寫層級的檔案
        same(&raw(&with(&[tag_of(0, 0, 0, &[("ALBUM/TITLE", "輯"), ("ALBUM/ARTIST", "團"), ("TRACK/TITLE", "歌"), ("TRACK/ARTIST", "人"), ("TRACK/ARTIST/SORT_WITH", "x")])])),
            &[("album", &["輯"]), ("albumartist", &["團"]), ("title", &["歌"]), ("artist", &["人"])]);
        // 好幾種語言時取主要的
        let lang = |v: &str, main: u64| el(0x67c8, &[el(0x45a3, b"TITLE"), uint(0x4484, main), el(0x4487, v.as_bytes())].concat());
        same(&raw(&with(&[el(0x7373, &[lang("Song", 0), lang("歌", 1)].concat())])), &[("title", &["歌"])]);
    }

    /// mkvmerge 收 FLAC 時，原本的標籤留在解碼設定裡；有新的標籤就不用。
    #[test]
    fn flac_comment() {
        let c = b"\0\0\0\0\x01\0\0\0\x07\0\0\0TITLE=a";
        let p = flac(48000, &[&[0x84, 0, 0, c.len() as u8][..], c].concat());
        same(&raw(&one("A_FLAC", &p, &[], 1.0, &[b"x"])), &[("title", &["a"])]);
        let t = el(TAGS, &tag_of(30, 0, 0, &[("ARTIST", "b")]));
        same(&raw(&file(&[el(TRACKS, &track(1, "A_FLAC", &p, &[])), t])), &[("artist", &["b"])]);
    }

    /// 和 mpv 0.41 逐一比對過（各種組合 98 個檔案）：只看「預設」與順序，沒寫就是預設。
    #[test]
    fn default_track() {
        let pick = |flags: &[&[(u32, u64)]]| {
            let all = flags.iter().enumerate().flat_map(|(i, f)| track(i as u64 + 1, "A_AC3", b"", &f.iter().map(|x| uint(x.0, x.1)).collect::<Vec<_>>())).collect::<Vec<_>>();
            let video = el(0xae, &[uint(0xd7, 9), uint(0x83, 1), el(0x86, b"V_VP8")].concat());
            let mut s = src(&file(&[el(TRACKS, &[video, all].concat())]));
            Shape::new(&mut s, 0).unwrap().track(&mut s).unwrap().unwrap().number
        };
        let (no, yes, forced, off) = ((0x88, 0), (0x88, 1), (0x55aa, 1), (0xb9, 0));
        assert_eq!(pick(&[&[], &[]]), 1);
        assert_eq!(pick(&[&[no], &[yes]]), 2);
        assert_eq!(pick(&[&[no], &[]]), 2);
        assert_eq!(pick(&[&[no], &[no]]), 1);
        assert_eq!(pick(&[&[no], &[yes], &[yes]]), 2);
        assert_eq!(pick(&[&[no], &[no, forced], &[no]]), 1);
        assert_eq!(pick(&[&[yes, off], &[yes]]), 1);
    }

    /// 播不了的要先說，歌名照樣讀得到。
    #[test]
    fn cannot_play() {
        let why = |codec: &str, private: &[u8], more: &[Vec<u8>]| {
            let b = one(codec, private, &[&[sound_of(48000.0, 0.0, 2, 16)], more].concat(), 2.0, &[b"x"]);
            let r = read(&mut src(&b), 0).unwrap();
            assert_eq!(r.err.as_deref(), locked(&mut src(&b), 0).unwrap());
            assert_eq!(r.dur, 2.0);
            r.err
        };
        for c in ["A_AAC", "A_AAC/MPEG4/LC/SBR", "A_AC3", "A_AC3/BSID9", "A_ALAC", "A_DTS", "A_DTS/LOSSLESS", "A_EAC3", "A_FLAC", "A_MLP", "A_MPEG/L1", "A_MPEG/L2", "A_MPEG/L3", "A_OPUS", "A_PCM/FLOAT/IEEE", "A_PCM/INT/BIG", "A_PCM/INT/LIT", "A_QUICKTIME", "A_TRUEHD", "A_TTA1", "A_VORBIS", "A_WAVPACK4"] {
            assert_eq!(why(c, b"", &[]), None, "{c}");
        }
        for c in ["A_REAL/COOK", "A_ATRAC/AT1", "A_QUICKTIME/QDM2", "A_MPC", "A_MS/ACM", "A_"] {
            assert_eq!(why(c, b"", &[]).as_deref(), Some(FOREIGN), "{c}");
        }
        let acm = |tag: u16, bits: u16| [&tag.to_le_bytes()[..], &[2, 0, 0x80, 0xbb, 0, 0, 0, 0, 0, 0, 4, 0], &bits.to_le_bytes(), &[22, 0], &[0; 6], &1u16.to_le_bytes(), &[0; 14]].concat();
        for (tag, bits, ok) in [(1, 16, true), (1, 64, false), (3, 32, true), (0x55, 0, true), (0x163, 24, true), (0xfffe, 24, true), (0x31, 0, false), (0x2048, 0, false)] {
            assert_eq!(why("A_MS/ACM", &acm(tag, bits), &[]).is_none(), ok, "{tag:x}");
        }
        let layer = |kind: Vec<u8>| el(0x6d80, &el(0x6240, &kind));
        assert_eq!(why("A_FLAC", b"", &[layer([uint(0x5033, 1), el(0x5035, b"")].concat())]).as_deref(), Some(SECRET));
        for how in 0..4 {
            assert_eq!(why("A_FLAC", b"", &[layer(el(0x5034, &uint(0x4254, how)))]), None);
        }
        assert_eq!(why("A_FLAC", b"", &[layer(el(0x5034, &uint(0x4254, 9)))]).as_deref(), Some(FOREIGN));
        let video = el(0xae, &[uint(0x83, 1), el(0x86, b"V_VP8")].concat());
        let b = file(&[el(TRACKS, &video), el(TAGS, &tag_of(30, 0, 0, &[("TITLE", "歌")]))]);
        let r = read(&mut src(&b), 0).unwrap();
        assert_eq!((r.err.as_deref(), r.raw["title"][0].as_str(), locked(&mut src(&b), 0).unwrap()), (Some(SILENT), "歌", Some(SILENT)));
        assert!(read(&mut src(&[head("別的"), el(SEGMENT, b"")].concat()), 0).is_err());
        assert!(read(&mut src(&[head("webm"), el(SEGMENT, &el(TRACKS, &pcm()))].concat()), 0).is_ok());
    }

    fn seen(codec: &str, private: &[u8], audio: Vec<u8>, blocks: &[&[u8]]) -> Sound {
        let b = one(codec, private, &[audio], 1.0, blocks);
        let (s, p) = (sound(&mut src(&b), 0).unwrap(), read(&mut src(&b), 0).unwrap());
        let lossless = s.codec == Codec::MkaLossless;
        assert_eq!((p.rate, p.bits), (i64::from(s.rate), if lossless { i64::from(s.bits) } else { 0 }));
        s
    }

    #[test]
    fn specs() {
        let a = |rate, depth| sound_of(rate, 0.0, 2, depth);
        let s = Sound { codec: Codec::MkaLossless, rate: 48000, channels: 2, ..Default::default() };
        assert_eq!(seen("A_PCM/INT/LIT", b"", a(48000.0, 24), &[]), Sound { bits: 24, ..s });
        assert_eq!(seen("A_PCM/INT/BIG", b"", a(48000.0, 0), &[]), Sound { bits: 16, ..s });
        assert_eq!(seen("A_PCM/FLOAT/IEEE", b"", a(48000.0, 32), &[]), Sound { bits: 32, float: true, ..s });
        assert_eq!(seen("A_TTA1", b"", a(48000.0, 24), &[]), Sound { bits: 24, ..s });
        // 編碼設定比外殼準
        assert_eq!(seen("A_ALAC", &[&[0, 0, 0x10, 0, 0, 20][..], &[0; 18]].concat(), a(48000.0, 0), &[]), Sound { bits: 20, ..s });
        assert_eq!(seen("A_FLAC", &flac(48000, b""), a(8000.0, 16), &[]), Sound { bits: 24, frames: Some(48000), ..s });
        // 浮點寫在第一塊聲音裡
        let wv = |flags: u8| [&[0, 1, 0, 0, flags, 0, 0, 0][..], &[0; 8]].concat();
        assert_eq!(seen("A_WAVPACK4", b"", a(48000.0, 32), &[&wv(0x83)]), Sound { bits: 32, float: true, ..s });
        assert_eq!(seen("A_WAVPACK4", b"", a(48000.0, 0), &[&wv(2)]), Sound { bits: 24, ..s });
        // TrueHD 外殼常常寫 16
        assert_eq!(seen("A_TRUEHD", b"", a(48000.0, 16), &[]), Sound { bits: 24, ..s });
        assert_eq!(seen("A_MLP", b"", a(48000.0, 24), &[b"\0\0\0\0\xf8\x72\x6f\xbb\x0f\0"]), Sound { bits: 16, ..s });
        assert_eq!(seen("A_MLP", b"", a(48000.0, 16), &[]), Sound { bits: 24, ..s });
        let l = Sound { codec: Codec::Mka, ..s };
        // Opus 解出來一定是 48000；有損的不寫位元數
        assert_eq!(seen("A_OPUS", b"", a(44100.0, 32), &[]), l);
        assert_eq!(seen("A_AC3", b"", a(48000.0, 16), &[]), l);
        // HE-AAC：外殼寫的、設定開頭寫的、設定後面補的；最後一個還把單聲道變成立體聲
        assert_eq!(seen("A_AAC", b"", sound_of(24000.0, 48000.0, 2, 0), &[]), l);
        assert_eq!(seen("A_AAC", &[0x2b, 0x11, 0x88, 0], a(24000.0, 0), &[]), l);
        assert_eq!(seen("A_AAC", &[0x13, 0x08, 0x56, 0xe5, 0x9d, 0x48, 0x80], sound_of(24000.0, 0.0, 1, 0), &[]), l);
        assert_eq!(seen("A_AAC", &[0x11, 0x90], a(48000.0, 0), &[]), l);
    }

    /// 依位元寫。
    fn bits(list: &[(u32, usize)]) -> Vec<u8> {
        let s: String = list.iter().map(|(v, n)| format!("{v:0n$b}")).collect();
        s.as_bytes().chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, x)| b | (x & 1) << (7 - i))).collect()
    }

    /// DTS-HD MA 和一般的 DTS 用同一個代號，看第一格有沒有無損的那一層。
    #[test]
    fn dts() {
        let a = || sound_of(48000.0, 0.0, 6, 16);
        let core = b"\x7f\xfe\x80\x01\0\0";
        let lossy = Sound { codec: Codec::Mka, rate: 48000, channels: 6, ..Default::default() };
        assert_eq!(seen("A_DTS", b"", a(), &[core]), lossy);
        let ext = bits(&[(0x6458_2025, 32), (0, 8), (0, 2), (0, 1), (99, 8), (999, 16), (1, 1), (0, 5), (0, 1), (0, 6), (1, 1), (0, 8), (1, 1), (0, 2), (0, 2), (1, 2), (0, 4), (0, 4), (899, 16), (60, 9), (0, 3),
            (1, 1), (0, 4), (1, 1), (0, 24), (1, 1), (1, 10), (0, 16), (23, 5), (13, 4), (7, 8), (0, 7)]);
        assert_eq!(seen("A_DTS", b"", a(), &[&[core, &ext[..]].concat()]), lossy);
        let full = [core, &ext[..], b"\x41\xa2\x95\x47"].concat();
        assert_eq!(seen("A_DTS", b"", a(), &[&full]), Sound { codec: Codec::MkaLossless, rate: 96000, bits: 24, channels: 8, ..Default::default() });
    }

    /// 剪過的檔案裡，STREAMINFO 還是原本那首的長度。
    #[test]
    fn frames_only_when_sure() {
        let n = |n, secs| sound(&mut src(&one("A_FLAC", &flac(n, b""), &[], secs, &[b"x"])), 0).unwrap().frames;
        assert_eq!(n(480_000, 10.0), Some(480_000));
        assert_eq!(n(480_000, 10.001), Some(480_000));
        assert_eq!(n(480_000, 9.9), None);
        assert_eq!(n(0, 10.0), None);
        let b = one("A_FLAC", &flac(480_000, b""), &[], 10.0, &[b"abcdef"]);
        assert_eq!(sound(&mut src(&b[..b.len() - 1]), 0).unwrap().frames, None);
    }

    /// 邊錄邊寫的沒有長度：看最後一塊聲音的時間。
    #[test]
    fn no_length() {
        let blind = |id: u32, body: &[u8]| [&id.to_be_bytes()[..], &[0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff], body].concat();
        let c = |base| cluster(base, &[b"a", b"b", b"c"])[12..].to_vec();
        let info = el(INFO, &uint(0x2a_d7b1, 1_000_000));
        let t = |more: &[Vec<u8>]| el(TRACKS, &track(1, "A_AC3", b"", more));
        let make = |t: Vec<u8>| [head("matroska"), blind(SEGMENT, &[info.clone(), t, blind(CLUSTER, &c(0)), blind(CLUSTER, &c(5000))].concat())].concat();
        assert_eq!(read(&mut src(&make(t(&[]))), 0).unwrap().dur, 5.06);
        assert_eq!(read(&mut src(&make(t(&[uint(0x23_e383, 32_000_000)]))), 0).unwrap().dur, 5.072);
    }

    #[test]
    fn covers() {
        let pic = |name: &str, mime: &str, data: &[u8]| el(0x61a7, &[el(0x466e, name.as_bytes()), el(0x4660, mime.as_bytes()), el(0x465c, data), uint(0x46ae, 1)].concat());
        let all = [pic("a.ttf", "font/ttf", b"font"), pic("back.jpg", "image/jpeg", b"back"), pic("small_cover.png", "image/png", b"small"), pic("COVER.JPG", "application/octet-stream", b"front"), pic("cover_land.png", "image/png", b"wide")].concat();
        for b in [file(&[el(TRACKS, &pcm()), el(ATTACHMENTS, &all), cluster(0, &[b"x"])]), listed(&[(TRACKS, el(TRACKS, &pcm())), (CLUSTER, el(CLUSTER, &[0; 100_000])), (ATTACHMENTS, el(ATTACHMENTS, &all))])] {
            let mut out = Pics::default();
            pictures(&mut src(&b), 0, &mut out).unwrap();
            assert_eq!(out.sorted(), [&b"front"[..], b"wide", b"small", b"back"]);
        }
    }

    /// 標籤多半在檔尾，中間是好幾 GB 的聲音；不能走過去找。
    #[cfg(target_os = "linux")]
    #[test]
    fn few_reads() {
        use std::os::unix::fs::FileExt;
        let count = || std::fs::read_to_string("/proc/thread-self/io").unwrap().lines().find_map(|l| l.strip_prefix("syscr: ")?.parse::<u64>().ok()).unwrap();
        let idle = { let a = count(); count() - a };
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.mka");
        let tags = el(TAGS, &tag_of(30, 0, 0, &[("TITLE", "歌")]));
        // 聲音是檔案裡的空洞，不佔磁碟
        const HOLE: u64 = 3 << 30;
        let make = |head: Vec<u8>, body: Vec<u8>| {
            let f = std::fs::File::create(&p).unwrap();
            f.write_all_at(&head, 0).unwrap();
            f.write_all_at(&body, head.len() as u64 + HOLE).unwrap();
        };
        let base = [info(3.0), el(TRACKS, &pcm())].concat();
        let hollow = [&CLUSTER.to_be_bytes()[..], &(1u64 << 56 | HOLE).to_be_bytes()].concat();
        let shell = |inside: Vec<u8>| [head("matroska"), SEGMENT.to_be_bytes().to_vec(), (1u64 << 56 | (inside.len() as u64 + HOLE + tags.len() as u64)).to_be_bytes().to_vec(), inside].concat();
        let entry = |at: u64| el(SEEK_HEAD, &el(0x4dbb, &[el(0x53ab, &TAGS.to_be_bytes()), uint(0x53ac, at)].concat()));
        let at = (entry(0).len() + base.len() + hollow.len()) as u64 + HOLE;
        for (inside, most) in [([entry(at), base.clone(), hollow.clone()].concat(), 2), ([base.clone(), hollow.clone()].concat(), 2), ([entry(at + 5), base, hollow].concat(), 3)] {
            make(shell(inside), tags.clone());
            let a = count();
            let r = crate::tags::read(&p);
            assert_eq!(count() - a - idle, most, "{r}");
            assert_eq!((&r["title"], &r["dur"], &r["ok"]), (&"歌".into(), &3.0.into(), &true.into()));
            let a = count();
            assert_eq!(crate::tags::locked(&p), None);
            assert_eq!(count() - a - idle, 1);
        }
    }

    fn all(b: &[u8]) -> Duration {
        let mut s = src(b);
        let t = Instant::now();
        let _ = (read(&mut s, 0), sound(&mut s, 0), locked(&mut s, 0), texts(&mut s, 0), pictures(&mut s, 0, &mut Pics::default()));
        t.elapsed()
    }

    /// 隨機改、切、插，都不能當掉或卡住。
    #[test]
    fn broken() {
        let pic = el(ATTACHMENTS, &el(0x61a7, &[el(0x466e, b"cover.jpg"), el(0x4660, b"image/jpeg"), el(0x465c, b"\xff\xd8\xff")].concat()));
        let tags = [tag_of(50, 0, 0, &[("TITLE", "a"), ("ARTIST", "b")]), tag_of(30, 101, 0, &[("TITLE", "c"), ("CUESHEET", "d")])].concat();
        let tracks = [track(1, "A_FLAC", &flac(480_000, b""), &[sound_of(48000.0, 0.0, 2, 24)]), track(2, "A_WAVPACK4", b"\x10\x04", &[sound_of(48000.0, 0.0, 2, 0)]), track(3, "A_AAC", &[0x13, 0x08, 0x56, 0xe5, 0x9d, 0x48, 0x80], &[])].concat();
        let seeds = [
            listed(&[(INFO, info(10.0)), (TRACKS, el(TRACKS, &tracks)), (ATTACHMENTS, pic.clone()), (CLUSTER, cluster(0, &[b"abcdefghijkl", b"x"])), (TAGS, el(TAGS, &tags))]),
            file(&[el(TRACKS, &track(1, "A_DTS", b"", &[])), pic, cluster(0, &[b"\x64\x58\x20\x25abcdefghijklmnopqrstuvwxyz\x41\xa2\x95\x47"]), cluster(9, &[b"x", b"y"]), el(TAGS, &tags)]),
        ];
        let mut rng = fastrand::Rng::with_seed(7);
        let mut worst = Duration::ZERO;
        for i in 0..20_000 {
            let mut b = seeds[i % 2].clone();
            for _ in 0..rng.usize(1..6) {
                if b.is_empty() {
                    break;
                }
                let at = rng.usize(..b.len());
                match rng.u8(..6) {
                    0 => b.truncate(at + 1),
                    1 => drop(b.splice(at..at, (0..rng.usize(1..20)).map(|_| 0xff))),
                    2 => drop(b.drain(at..(at + rng.usize(1..20)).min(b.len()))),
                    3 => b[at] = [0, 1, 0x7f, 0x80, 0xff][rng.usize(..5)],
                    _ => b[at] = rng.u8(..),
                }
            }
            worst = worst.max(all(&b));
        }
        // 平常最久 0.03 秒；放寬是因為別的測試同時在跑
        assert!(worst < Duration::from_secs(1), "{worst:?}");
    }

    /// 故意做來拖時間的：一層包一層、幾百萬個空元素、到處都是代號。
    #[test]
    fn slow_on_purpose() {
        let mut deep = Vec::new();
        for _ in 0..2000 {
            deep = el(0x67c8, &deep);
        }
        let head = [info(0.0), el(TRACKS, &pcm())].concat();
        let many = |unit: &[u8], n: usize| unit.repeat(n / unit.len());
        const BIG: usize = 5 << 20;
        let cases = [
            file(&[head.clone(), el(TAGS, &el(0x7373, &deep))]),
            file(&[head.clone(), el(TAGS, &many(&[0x73, 0x73, 0x80], BIG))]),
            file(&[head.clone(), el(TAGS, &el(0x7373, &many(&[0x67, 0xc8, 0x80], BIG)))]),
            file(&[head.clone(), el(TAGS, &el(0x7373, &many(&el(0x67c8, &[el(0x45a3, b"ARTIST"), el(0x4487, b"x")].concat()), BIG)))]),
            file(&[el(TRACKS, &many(&[0xae, 0x80], BIG))]),
            file(&[el(TRACKS, &el(0xae, &many(&[0x6d, 0x80, 0x83, 0x62, 0x40, 0x80], BIG)))]),
            file(&[head.clone(), el(ATTACHMENTS, &many(&[0x61, 0xa7, 0x80], BIG))]),
            file(&[head.clone(), many(&[0xec, 0x80], BIG)]),
            file(&[head.clone(), many(&TAGS.to_be_bytes(), BIG)]),
            file(&[head.clone(), many(&[CLUSTER.to_be_bytes().to_vec(), vec![0xff]].concat(), BIG)]),
            file(&[head.clone(), many(&[CLUSTER.to_be_bytes().to_vec(), vec![0xff, 0xe7, 0x81, 1], many(&[0xa3, 0x85, 0x81, 0, 0, 0x80, 0], 100_000)].concat(), BIG)]),
            file(&[many(&el(SEEK_HEAD, &many(&el(0x4dbb, &[el(0x53ab, &SEEK_HEAD.to_be_bytes()), uint(0x53ac, 0)].concat()), 20_000)), BIG)]),
        ];
        for (i, b) in cases.iter().enumerate() {
            // 五件事都做一遍；有最佳化時每個都在 0.04 秒以內
            let t = all(b);
            assert!(t < Duration::from_secs(5), "{i} {t:?}");
        }
    }
}
