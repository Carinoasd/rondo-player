//! 從 ISO 裡拿出一格一格（1/75 秒）的 DSD。
//!
//! 每個磁區開頭寫著裡面有哪幾段、哪些是一格的開頭與它的時間；一格常常跨好幾個磁區。
//! 位置一律用磁區裡寫的時間找，不靠算的，所以三種排法（兩種 DSD、DST）都一樣處理。
use super::dst::{Decoder, FRAME};
use super::toc::{self, Image, Stop, Toc, Track, RATE, SECTOR};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 雙聲道一格的位元組數。
pub const SIZE: usize = FRAME * 2;
/// 聽不到聲音的 DSD。
const SILENCE: u8 = 0x69;
/// 一次讀幾個磁區。
const BATCH: usize = 32;
/// 找不到想要的那一格時，最多往後讀幾個磁區。
const LOST: u64 = 512;
/// 時間碼的上限。
const TOP: i64 = 256 * 60 * RATE;

/// 一個磁區裡的一段聲音。
struct Piece {
    /// 一格從這裡開始：第幾格、總共幾段（只有 DST 寫）
    start: Option<(i64, u32)>,
    at: usize,
    len: usize,
}

/// 看不懂的磁區是 None。沒有解密的內容幾乎不可能剛好全部對得上。
fn sector(b: &[u8]) -> Option<(bool, Vec<Piece>)> {
    let h = *b.first()?;
    let (packets, infos, dst) = (usize::from(h >> 5), usize::from(h >> 2 & 7), h & 1 == 1);
    let one = if dst { 4 } else { 3 };
    let mut info = 1 + packets * 2;
    let mut at = info + infos * one;
    let (mut out, mut used) = (Vec::with_capacity(packets), 0);
    for i in 0..packets {
        let p = u16::from_be_bytes([b[1 + i * 2], b[2 + i * 2]]);
        let (first, kind, len) = (p >> 15 == 1, p >> 11 & 7, usize::from(p & 0x7ff));
        if at + len > SECTOR || !matches!(kind, 2 | 3 | 7) {
            return None;
        }
        if kind == 2 {
            let mut start = None;
            if first {
                let t = b.get(info..info + one)?;
                if used == infos || t[1] >= 60 || i64::from(t[2]) >= RATE {
                    return None;
                }
                let n = (i64::from(t[0]) * 60 + i64::from(t[1])) * RATE + i64::from(t[2]);
                start = Some((n, if dst { u32::from(t[3] >> 2 & 31) } else { 0 }));
                (info, used) = (info + one, used + 1);
            }
            out.push(Piece { start, at, len });
        }
        at += len;
    }
    (packets > 0 && used == infos).then_some((dst, out))
}

/// 一張可以播的 SACD。
#[derive(Debug)]
pub struct Disc {
    pub path: PathBuf,
    pub toc: Toc,
    /// 總共幾格；每一首的 `start` 都從同一個起點算
    pub frames: i64,
    /// 已經確認過的位置：格、磁區
    marks: Vec<(i64, u64)>,
}

const LOCKED: &str = "這個 SACD ISO 還有保護，不能播放";

impl Disc {
    /// 讀目錄，並到每一首的開頭看一眼：時間對不對得上、聲音是不是真的讀得懂。
    pub fn open(path: &Path) -> toc::Result<Self> {
        let mut image = Image::open(path)?;
        let mut toc = toc::read(&mut image)?;
        toc.last = toc.last.min(image.sectors.saturating_sub(1));
        let mut b = Vec::new();
        let mut look = |at: u64, n: usize| -> toc::Result<Vec<(i64, u64)>> {
            image.read(at, n, &mut b)?;
            Ok(b.as_chunks::<SECTOR>().0.iter().enumerate().filter_map(|(i, s)| Some((i, sector(s)?.1))).flat_map(|(i, l)| l.into_iter().filter_map(move |p| Some((p.start?.0, at + i as u64)))).collect())
        };
        let mut seen: Vec<Option<(i64, u64)>> = Vec::new();
        for t in &toc.tracks {
            // 寫的磁區裡可能有前一首的最後一格；要這一首自己的，沒有的話才用第一個
            let ok = (toc.first..=toc.last).contains(&t.sector);
            let l = if ok { look(t.sector, 8)? } else { Vec::new() };
            seen.push(l.iter().find(|x| x.0 == t.start).or(l.first()).copied());
        }
        let begin = look(toc.first, 16)?.first().copied();
        let from = toc.last.saturating_sub(15).max(toc.first);
        let last = look(from, 16)?.into_iter().map(|x| x.0).max();
        if begin.is_none() && seen.iter().all(Option::is_none) {
            return Err(Stop::Bad(LOCKED));
        }
        // 目錄寫的時間都在這一區裡面的，就是對的；起始磁區可能寫得比較早，不能拿來改時間
        let inside = begin.zip(last).is_some_and(|(b, l)| toc.tracks.iter().all(|t| (b.0..=l).contains(&t.start)));
        if !inside {
            align(&mut toc.tracks, &seen);
        }
        let mut marks: Vec<(i64, u64)> = begin.into_iter().chain(seen.into_iter().flatten()).collect();
        marks.sort_unstable();
        marks.dedup_by_key(|x| x.0);
        // 時間往前、位置卻往後的不可信
        let mut kept: Vec<(i64, u64)> = Vec::new();
        for m in marks {
            if kept.last().is_none_or(|k| m.1 >= k.1) {
                kept.push(m);
            }
        }
        let done = toc.tracks.last().map_or(0, |t| t.start + t.len);
        let frames = last.map_or(done, |n| n + 1).min(TOP);
        // 檔案不完整時，後面的歌不在裡面
        toc.tracks.retain(|t| t.start < frames);
        if toc.tracks.is_empty() {
            return Err(Stop::Bad("SACD 的內容不完整"));
        }
        let me = Self { path: path.into(), toc, frames, marks: kept };
        me.sound()?;
        Ok(me)
    }

    /// 磁區的開頭看得懂、聲音卻是亂的：直接播會是很大聲的雜音，寧可不播。
    /// 真的 DSD 為了把雜訊推到聽不見的地方，相鄰的位元常常不同；亂數只有一半。
    fn sound(&self) -> toc::Result<()> {
        let mut r = Reader::new(self)?;
        let (mut noise, mut none, mut all) = (0, 0, 0);
        let step = (self.toc.tracks.len() / 8).max(1);
        for t in self.toc.tracks.iter().step_by(step) {
            let at = (t.start + t.len / 2).min(self.frames - 1);
            let (mut ok, mut some) = (false, false);
            for f in at..(at + 3).min(self.frames) {
                let (d, real) = r.frame(f)?;
                let flips: u32 = (0..2).map(|c| d[c..].iter().step_by(2).map(|b| (b ^ (b >> 1)) & 0x7f).map(u8::count_ones).sum::<u32>()).sum();
                let part = f64::from(flips) / (SIZE * 7) as f64;
                some |= real;
                ok |= real && !(0.49..0.51).contains(&part);
            }
            all += 1;
            noise += i32::from(some && !ok);
            none += i32::from(!some);
        }
        match () {
            _ if noise * 2 > all => Err(Stop::Bad(LOCKED)),
            _ if (noise + none) * 2 > all => Err(Stop::Bad("SACD 的內容不完整")),
            _ => Ok(()),
        }
    }

    /// 每一首的起訖，單位是格。中間的空白算在前一首，和 CD 一樣，連著聽時一秒都不少。
    pub fn cut(&self, i: usize) -> (i64, i64) {
        let t = &self.toc.tracks[i];
        (t.start, self.toc.tracks.get(i + 1).map_or(self.frames.min(t.start + t.len.max(1)), |n| n.start))
    }
}

/// 目錄寫的時間和磁區裡的時間，起點可能不同。以磁區裡的為準。
fn align(tracks: &mut [Track], seen: &[Option<(i64, u64)>]) {
    let off: Vec<Option<i64>> = tracks.iter().zip(seen).map(|(t, s)| Some(s.as_ref()?.0 - t.start)).collect();
    let mut known = off.iter().flatten();
    let Some(first) = known.next().copied() else { return };
    // 差一兩格是磁區從中間開始，不是起點不同
    if off.iter().flatten().all(|d| d.abs() <= 3) {
        return;
    }
    if known.all(|d| (d - first).abs() <= 3) {
        if tracks.iter().all(|t| t.start + first >= 0) {
            tracks.iter_mut().for_each(|t| t.start += first);
        }
        return;
    }
    let real: Option<Vec<i64>> = seen.iter().map(|s| s.map(|x| x.0)).collect();
    if let Some(r) = real.filter(|r| r.windows(2).all(|w| w[0] < w[1])) {
        tracks.iter_mut().zip(r).for_each(|(t, r)| t.start = r);
    }
}

// ---------- 讀聲音 ----------

/// 還沒解壓縮的一格。
struct Raw {
    n: i64,
    dst: bool,
    data: Vec<u8>,
}

/// 照順序讀最快；跳到別的地方時重新找位置。
pub struct Reader {
    image: Image,
    first: u64,
    last: u64,
    marks: Vec<(i64, u64)>,
    frames: i64,
    /// 下一個要讀的磁區
    next: u64,
    buf: Vec<u8>,
    /// 正在組的一格，以及還差幾段
    open: Option<(Raw, u32)>,
    ready: VecDeque<Raw>,
    /// 時間接不上前一格的；下一格接得上它才算數
    odd: Option<Raw>,
    /// 從這一格起，繼續往後讀就遇得到
    from: i64,
    /// 最近看到的最後一格
    past: i64,
    /// 從第幾格到第幾格之前，什麼都沒有
    hole: (i64, i64),
    dst: Decoder,
    /// 解開的最近幾格
    done: VecDeque<(i64, Arc<[u8]>, bool)>,
}

impl Reader {
    pub fn new(d: &Disc) -> toc::Result<Self> {
        let image = Image::open(&d.path)?;
        Ok(Self { image, first: d.toc.first, last: d.toc.last, marks: d.marks.clone(), frames: d.frames, next: d.toc.first, buf: Vec::new(), open: None, ready: VecDeque::new(), odd: None, from: 0, past: -100,
            hole: (0, 0), dst: Decoder::new(2), done: VecDeque::new() })
    }

    /// 第 `n` 格的聲音（雙聲道輪流一個位元組），以及是不是真的有。壞掉、沒有的用無聲代替，不讓一個壞磁區停住整首。
    pub fn frame(&mut self, n: i64) -> io::Result<(Arc<[u8]>, bool)> {
        if let Some(x) = self.done.iter().find(|x| x.0 == n) {
            return Ok((x.1.clone(), x.2));
        }
        let mut out = None;
        if (0..self.frames).contains(&n) {
            if let Some(r) = self.find(n)? {
                let mut b = vec![SILENCE; SIZE];
                let ok = if r.dst { self.dst.frame(&r.data, &mut b).is_ok() } else { r.data.len() == SIZE && { b.copy_from_slice(&r.data); true } };
                if ok {
                    out = Some(b);
                }
            }
        }
        let real = out.is_some();
        let b: Arc<[u8]> = out.unwrap_or_else(|| vec![SILENCE; SIZE]).into();
        self.done.push_back((n, b.clone(), real));
        if self.done.len() > 8 {
            self.done.pop_front();
        }
        Ok((b, real))
    }

    fn find(&mut self, n: i64) -> io::Result<Option<Raw>> {
        if (self.hole.0..self.hole.1).contains(&n) {
            return Ok(None);
        }
        if n < self.from || n > self.past + 48 {
            self.seek(n)?;
        }
        self.from = n;
        let end = self.next + LOST;
        loop {
            while let Some(r) = self.ready.front() {
                match r.n.cmp(&n) {
                    std::cmp::Ordering::Less => drop(self.ready.pop_front()),
                    std::cmp::Ordering::Equal => {
                        self.from = n + 1;
                        return Ok(self.ready.pop_front());
                    }
                    // 這一格不見了
                    std::cmp::Ordering::Greater => return Ok(None),
                }
            }
            if self.next > self.last || self.next > end {
                // 最後一格後面沒有下一格可以證明它完整
                let mut last: Vec<Raw> = self.open.take().map(|x| x.0).into_iter().chain(self.odd.take()).filter(|r| r.n >= n).collect();
                let r = last.iter().position(|r| r.n == n).map(|i| last.swap_remove(i));
                // 後面那一格等一下就會要
                self.odd = last.into_iter().min_by_key(|r| r.n);
                if r.is_none() && self.odd.is_none() {
                    let to = self.beyond(n)?;
                    self.hole = (n, to.map_or(self.frames, |x| x.0));
                    // 下次直接從那裡接，不用再猜
                    if let Some(x) = to {
                        let i = self.marks.partition_point(|m| m.0 < x.0);
                        if self.marks.get(i).is_none_or(|m| m.0 > x.0 && m.1 >= x.1) && (i == 0 || self.marks[i - 1].1 <= x.1) {
                            self.marks.insert(i, x);
                        }
                    }
                }
                return Ok(r);
            }
            self.pull()?;
        }
    }

    /// 再讀一批磁區，組好的放進 `ready`。
    fn pull(&mut self) -> io::Result<()> {
        let n = BATCH.min((self.last - self.next + 1) as usize);
        let mut b = std::mem::take(&mut self.buf);
        self.image.read(self.next, n, &mut b)?;
        if b.is_empty() {
            self.next = self.last + 1;
        }
        for s in b.as_chunks::<SECTOR>().0 {
            self.next += 1;
            let Some((dst, pieces)) = sector(s) else {
                self.open = None;
                continue;
            };
            for p in pieces {
                if let Some((n, parts)) = p.start {
                    if let Some((r, _)) = self.open.take() {
                        self.push(r);
                    }
                    self.open = Some((Raw { n, dst, data: Vec::with_capacity(SIZE) }, parts));
                }
                let Some((r, left)) = &mut self.open else { continue };
                // 一格壓縮後不該比沒壓縮的大；留一倍的餘地
                if r.data.len() + p.len > SIZE * 2 {
                    self.open = None;
                    continue;
                }
                r.data.extend_from_slice(&s[p.at..p.at + p.len]);
                *left = left.saturating_sub(1);
                let whole = if r.dst { *left == 0 && p.start.is_none_or(|x| x.1 > 0) } else { r.data.len() == SIZE };
                if whole {
                    if let Some((r, _)) = self.open.take() {
                        self.push(r);
                    }
                }
            }
        }
        self.buf = b;
        Ok(())
    }

    fn push(&mut self, r: Raw) {
        // 一個壞掉的時間不能讓後面全部接不上：不連續的先放著
        let next = if r.n == self.past + 1 {
            self.odd = None;
            None
        } else if self.odd.as_ref().is_some_and(|o| o.n + 1 == r.n && o.n > self.past) {
            self.odd.take()
        } else {
            self.odd = Some(r);
            return;
        };
        self.past = r.n;
        self.ready.extend(next.into_iter().chain([r]));
    }

    /// 從 `at` 起幾個磁區裡，第一格的開頭。
    fn peek(&mut self, at: u64) -> io::Result<Option<(i64, u64)>> {
        let mut b = std::mem::take(&mut self.buf);
        self.image.read(at, 8, &mut b)?;
        let hit = b.as_chunks::<SECTOR>().0.iter().enumerate().find_map(|(i, s)| Some((sector(s)?.1.iter().find_map(|p| p.start)?.0, at + i as u64)));
        self.buf = b;
        Ok(hit.filter(|x| x.1 <= self.last))
    }

    /// 這裡有一大段讀不懂：找出後面第一個看得懂的是第幾格，才不必每一格都重找一次。
    fn beyond(&mut self, n: i64) -> io::Result<Option<(i64, u64)>> {
        let (mut low, mut step, mut hit) = (self.next, LOST, None);
        while low <= self.last {
            if let Some(x) = self.peek(low)?.filter(|x| x.0 > n) {
                hit = Some(x);
                break;
            }
            (low, step) = (low + step, step * 2);
        }
        let Some(mut hit) = hit.or(self.peek(self.last.saturating_sub(7).max(self.next))?.filter(|x| x.0 > n)) else { return Ok(None) };
        // 再往前找，看得懂的不要跳過
        let mut low = low.min(hit.1).saturating_sub(step / 2).max(self.next);
        while hit.1 > low + 8 {
            let at = low + (hit.1 - low) / 2;
            match self.peek(at)?.filter(|x| x.0 > n && x.0 <= hit.0) {
                Some(x) if x.1 < hit.1 => hit = x,
                Some(_) => break,
                None => low = at,
            }
        }
        Ok(Some(hit))
    }

    /// 停在 `n` 那一格開始的磁區，或前面一點。先照比例猜，猜不中再對半找。
    fn seek(&mut self, n: i64) -> io::Result<()> {
        let i = self.marks.partition_point(|m| m.0 <= n);
        let mut low = if i > 0 { self.marks[i - 1] } else { (0, self.first) };
        let mut high = self.marks.get(i).copied().unwrap_or((self.frames, self.last + 1));
        for turn in 0..40 {
            // 夠近了，直接讀過去
            if n - low.0 <= 4 || high.1 - low.1 <= 12 || high.0 <= low.0 {
                break;
            }
            let wide = high.1 - low.1;
            let guess = if turn < 6 { (wide as f64 * (n - low.0 - 1) as f64 / (high.0 - low.0) as f64) as u64 } else { wide / 2 };
            let at = low.1 + guess.clamp(1, wide - 1);
            match self.peek(at)? {
                Some(x) if x.0 <= n && x.0 >= low.0 && x.1 < high.1 => {
                    if x.1 == low.1 {
                        break;
                    }
                    low = x;
                }
                // 後面，或這裡看不懂
                Some(x) if x.0 < high.0 && x.0 > n => high = (x.0, at),
                _ => high.1 = at,
            }
        }
        (self.next, self.open, self.from, self.past) = (low.1, None, low.0, low.0 - 1);
        self.ready.clear();
        self.odd = None;
        Ok(())
    }
}

/// 最近開過的幾張，換歌、跳轉時不必重讀目錄。
#[derive(Default)]
pub struct Shelf(HashMap<PathBuf, (u64, std::time::SystemTime, Arc<Disc>)>);

impl Shelf {
    pub fn get(&self, path: &Path, now: (u64, std::time::SystemTime)) -> Option<Arc<Disc>> {
        self.0.get(path).filter(|x| (x.0, x.1) == now).map(|x| x.2.clone())
    }

    pub fn put(&mut self, path: &Path, now: (u64, std::time::SystemTime), d: Arc<Disc>) {
        if self.0.len() >= 8 {
            self.0.clear();
        }
        self.0.insert(path.into(), (now.0, now.1, d));
    }
}
