//! 做出 SACD ISO 測試檔。照公開的格式資料寫，沒有真的光碟可以對照。
#![allow(dead_code)]
use std::path::Path;

pub const SECTOR: usize = 2048;
/// 雙聲道一格
pub const FRAME: usize = 4704 * 2;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    ThreeIn14,
    ThreeIn16,
    Dst,
}

#[derive(Clone, Default)]
pub struct Song {
    /// 種類（1 歌名、2 演出者、3 作詞、4 作曲、5 編曲、0x81 起是讀音）與每種語言的文字
    pub text: Vec<(u8, Vec<Vec<u8>>)>,
    pub start: i64,
    pub len: i64,
    pub isrc: String,
    pub genre: u8,
}

pub fn song(title: &str, start: i64, len: i64) -> Song {
    Song { text: vec![(1, vec![title.into()])], start, len, ..Song::default() }
}

#[derive(Clone)]
pub struct Disc {
    pub album: Vec<Vec<u8>>,
    pub artist: Vec<Vec<u8>>,
    pub label: Vec<Vec<u8>>,
    /// 每種語言的字元集代號
    pub langs: Vec<u8>,
    pub catalog: String,
    pub year: u16,
    /// 共幾片、第幾片
    pub set: (u16, u16),
    pub genre: u8,
    pub songs: Vec<Song>,
    pub how: How,
    pub stereo: bool,
    pub multi: bool,
    /// 磁區時間碼從多少開始
    pub base: i64,
}

impl Disc {
    pub fn new(how: How, songs: Vec<Song>) -> Self {
        Self { album: vec!["Test Album".into()], artist: vec!["Tester".into()], label: vec!["Label".into()], langs: vec![2], catalog: "TEST-0001".into(), year: 2004, set: (1, 1), genre: 14,
            songs, how, stereo: true, multi: false, base: 0 }
    }

    pub fn frames(&self) -> i64 {
        self.songs.last().map_or(0, |s| s.start + s.len)
    }
}

fn put(b: &mut [u8], at: usize, v: &[u8]) {
    b[at..at + v.len()].copy_from_slice(v);
}

fn put16(b: &mut [u8], at: usize, v: usize) {
    put(b, at, &(v as u16).to_be_bytes());
}

fn put32(b: &mut [u8], at: usize, v: usize) {
    put(b, at, &(v as u32).to_be_bytes());
}

fn time(n: i64) -> [u8; 3] {
    [(n / 75 / 60) as u8, (n / 75 % 60) as u8, (n % 75) as u8]
}

fn fixed(s: &str) -> [u8; 16] {
    let mut b = if s.is_empty() { [0; 16] } else { [b' '; 16] };
    put(&mut b, 0, s.as_bytes());
    b
}

/// 一格要寫的內容。
pub struct Coded {
    pub dst: bool,
    pub data: Vec<u8>,
}

/// 把每一格排進磁區；回傳磁區與每一格從第幾個磁區開始。
pub fn mux(frames: &[Coded], how: How, base: i64) -> (Vec<u8>, Vec<usize>) {
    let cap = match how { How::ThreeIn14 => 2016, How::ThreeIn16 => 1764, How::Dst => 2045 };
    let (mut out, mut starts) = (Vec::new(), Vec::new());
    // 剩下的：第幾格、寫到哪裡
    let (mut n, mut at) = (0, 0);
    while n < frames.len() {
        let mut packets: Vec<(bool, usize, usize, usize)> = Vec::new();
        let mut used = 0;
        while n < frames.len() && packets.len() < 6 {
            let first = at == 0;
            let heads = 1 + (packets.len() + 1) * 2 + (packets.iter().filter(|p| p.0).count() + usize::from(first)) * if how == How::Dst { 4 } else { 3 };
            // 最後留兩個位元組給填充的標頭
            let room = (SECTOR - heads - 2).saturating_sub(used).min(cap - used.min(cap)).min(2045);
            if room == 0 || how == How::Dst && first && room < 16 {
                break;
            }
            let k = room.min(frames[n].data.len() - at);
            if first {
                starts.push(out.len() / SECTOR);
            }
            packets.push((first, n, at, k));
            (used, at) = (used + k, at + k);
            if at == frames[n].data.len() {
                (n, at) = (n + 1, 0);
            }
        }
        let infos = packets.iter().filter(|p| p.0).count();
        let one = if how == How::Dst { 4 } else { 3 };
        let head = 1 + (packets.len() + 1) * 2 + infos * one;
        let mut s = vec![0; SECTOR];
        s[0] = ((packets.len() + 1) << 5 | infos << 2 | usize::from(how == How::Dst)) as u8;
        let (mut p, mut i, mut d) = (1, 1 + (packets.len() + 1) * 2, head);
        for (first, f, from, k) in &packets {
            put16(&mut s, p, usize::from(*first) << 15 | 2 << 11 | k);
            p += 2;
            if *first {
                put(&mut s, i, &time(*f as i64 + base));
                i += one;
            }
            put(&mut s, d, &frames[*f].data[*from..from + k]);
            d += k;
        }
        put16(&mut s, p, 7 << 11 | (SECTOR - d));
        out.extend_from_slice(&s);
    }
    if how == How::Dst {
        // 每一格分成幾段，寫好之後才知道
        let mut parts = vec![0u8; frames.len()];
        let each = |out: &[u8], f: &mut dyn FnMut(usize, usize)| for (k, s) in out.chunks(SECTOR).enumerate() {
            let (packets, mut i) = ((s[0] >> 5) as usize, 1 + (s[0] >> 5) as usize * 2);
            for j in 0..packets {
                let h = usize::from(s[1 + j * 2]) << 8 | usize::from(s[2 + j * 2]);
                if h >> 11 & 7 == 2 {
                    let info = if h >> 15 == 1 { i += 4; i - 4 } else { 0 };
                    f(k * SECTOR + info, usize::from(info > 0));
                }
            }
        };
        let mut n = 0;
        each(&out, &mut |_, first| { n += first; parts[n - 1] += 1; });
        let mut at = Vec::new();
        each(&out, &mut |a, first| if first == 1 { at.push(a) });
        at.into_iter().zip(parts).for_each(|(a, p)| out[a + 3] = p << 2);
    }
    (out, starts)
}

fn texts(all: &[Vec<Vec<u8>>], lang: usize, id: &[u8; 8]) -> Vec<u8> {
    let mut b = vec![0; SECTOR];
    put(&mut b, 0, id);
    let mut at = 48;
    for (i, t) in all.iter().enumerate() {
        if let Some(t) = t.get(lang).filter(|t| !t.is_empty()) {
            put16(&mut b, 16 + i * 2, at);
            put(&mut b, at, t);
            at += t.len() + 1;
        }
    }
    b
}

fn master(d: &Disc, places: [(usize, usize); 2]) -> Vec<u8> {
    let mut b = vec![0; SECTOR];
    put(&mut b, 0, b"SACDMTOC\x01\x14");
    put16(&mut b, 16, d.set.0.into());
    put16(&mut b, 18, d.set.1.into());
    put(&mut b, 24, &fixed("SET-1"));
    put(&mut b, 88, &fixed(&d.catalog));
    put(&mut b, 104, &[1, 0, 0, d.genre]);
    for (i, (at, n)) in places.into_iter().enumerate().filter(|p| p.1.1 > 0) {
        put32(&mut b, 64 + i * 8, at);
        put16(&mut b, 84 + i * 2, n);
    }
    put16(&mut b, 120, d.year.into());
    put(&mut b, 122, &[3, 24]);
    b[128] = d.langs.len() as u8;
    for (i, c) in d.langs.iter().enumerate() {
        put(&mut b, 136 + i * 4, &[b'e', b'n', *c, 0]);
    }
    for l in 0..8 {
        b.extend(texts(&[d.album.clone(), d.artist.clone(), d.label.clone()], l, b"SACDText"));
    }
    let mut man = vec![0; SECTOR];
    put(&mut man, 0, b"SACD_Man");
    b.extend(man);
    b
}

fn area(d: &Disc, channels: u8, first: usize, last: usize, starts: &[usize]) -> Vec<u8> {
    let n = d.songs.len();
    let mut b = vec![0; SECTOR];
    put(&mut b, 0, if channels == 2 { b"TWOCHTOC" } else { b"MULCHTOC" });
    put(&mut b, 8, &[1, 20]);
    put(&mut b, 20, &[4, match d.how { How::Dst => 0, How::ThreeIn14 => 2, How::ThreeIn16 => 3 }]);
    put(&mut b, 32, &[channels, if channels == 2 { 0 } else { 4 << 3 }, channels]);
    put(&mut b, 64, &time(d.frames()));
    b[69] = n as u8;
    put32(&mut b, 72, first);
    put32(&mut b, 76, last);
    b[80] = d.langs.len() as u8;
    for (i, c) in d.langs.iter().enumerate() {
        put(&mut b, 88 + i * 4, &[b'e', b'n', *c, 0]);
    }
    let mut one = vec![0; SECTOR];
    put(&mut one, 0, b"SACDTRL1");
    let mut two = vec![0; SECTOR];
    put(&mut two, 0, b"SACDTRL2");
    let mut isrc = vec![0; SECTOR * 2];
    put(&mut isrc, 0, b"SACD_IGL");
    for (i, s) in d.songs.iter().enumerate() {
        let (a, z) = (starts[s.start as usize], starts.get((s.start + s.len) as usize).copied().unwrap_or(last - first + 1).max(starts[s.start as usize]));
        put32(&mut one, 8 + i * 4, first + a);
        put32(&mut one, 8 + 255 * 4 + i * 4, z - a);
        put(&mut two, 8 + i * 4, &time(s.start));
        put(&mut two, 8 + 255 * 4 + i * 4, &time(s.len));
        put(&mut isrc, 8 + i * 12, s.isrc.as_bytes());
        put(&mut isrc, 8 + 255 * 12 + 4 + i * 4, &[u8::from(s.genre > 0), 0, 0, s.genre]);
    }
    b.extend(one);
    b.extend(two);
    b.extend(isrc);
    for l in 0..d.langs.len() {
        // 歌多時一種語言會超過一個磁區
        let mut t = b"SACDTTxt".to_vec();
        t.resize(8 + n * 2, 0);
        t.resize(t.len().div_ceil(4) * 4, 0);
        for (i, s) in d.songs.iter().enumerate() {
            let items: Vec<(u8, &Vec<u8>)> = s.text.iter().filter_map(|(k, t)| Some((*k, t.get(l)?))).collect();
            if items.is_empty() {
                continue;
            }
            let at = t.len();
            put16(&mut t, 8 + i * 2, at);
            t.extend([items.len() as u8, 0, 0, 0]);
            for (k, x) in items {
                t.extend([k, 0x20]);
                t.extend(x);
                t.push(0);
                t.resize(t.len().div_ceil(4) * 4, 0);
            }
        }
        t.resize(t.len().div_ceil(SECTOR) * SECTOR, 0);
        b.extend(t);
    }
    let size = b.len() / SECTOR;
    put16(&mut b, 10, size);
    b
}

/// `coded` 是雙聲道區的每一格；多聲道區只有目錄，聲音是無聲。
pub fn iso(d: &Disc, coded: &[Coded]) -> Vec<u8> {
    let mut b = vec![0; 510 * SECTOR];
    put(&mut b, 16 * SECTOR, b"\x01CD001\x01");
    let (data, starts) = mux(coded, d.how, d.base);
    let toc = area(d, 2, 0, data.len() / SECTOR, &starts).len() / SECTOR;
    let two = 540;
    let first = two + toc;
    let last = first + data.len() / SECTOR - 1;
    let mut parts = Vec::new();
    let mut end = 540;
    if d.stereo {
        let t = area(d, 2, first, last, &starts);
        parts = [t.clone(), data, t].concat();
        end = last + 1 + toc;
    }
    let multi = if d.multi { area(d, 6, end + toc, end + toc + 1, &starts) } else { Vec::new() };
    let m = master(d, [(two, if d.stereo { toc } else { 0 }), (end, multi.len() / SECTOR)]);
    for _ in 0..3 {
        b.extend(&m);
    }
    b.extend(parts);
    b.extend(multi);
    b.resize(b.len() + 4 * SECTOR, 0);
    if d.stereo {
        // 目錄的備份在聲音後面
        for i in 0..3 {
            put32(&mut b, (510 + i * 10) * SECTOR + 68, last + 1);
        }
    }
    b
}

/// 有的工具把每個磁區前後的 16 個位元組也存進來。
pub fn raw(iso: &[u8]) -> Vec<u8> {
    iso.chunks(SECTOR).flat_map(|s| [&[0xee; 12][..], s, &[0xdd; 4]].concat()).collect()
}

/// 二階的 1 位元調變，左右聲道各一個頻率；一格一格接著做。
pub struct Tone {
    hz: [f64; 2],
    amp: f64,
    n: u64,
    s: [[f64; 2]; 2],
}

impl Tone {
    pub fn new(left: f64, right: f64, amp: f64) -> Self {
        Self { hz: [left, right], amp, n: 0, s: [[0.0; 2]; 2] }
    }

    pub fn frame(&mut self) -> Vec<u8> {
        let mut out = vec![0; FRAME];
        for i in 0..4704 * 8 {
            for c in 0..2 {
                let x = self.amp * (std::f64::consts::TAU * self.hz[c] * self.n as f64 / 2_822_400.0).sin();
                let s = &mut self.s[c];
                let y = if s[1] >= 0.0 { 1.0 } else { -1.0 };
                s[0] += x - y;
                s[1] += s[0] - y * 0.5;
                if y > 0.0 {
                    out[i / 8 * 2 + c] |= 0x80 >> (i % 8);
                }
            }
            self.n += 1;
        }
        out
    }

    pub fn frames(&mut self, n: i64) -> Vec<Vec<u8>> {
        (0..n).map(|_| self.frame()).collect()
    }
}

pub fn plain(f: &[Vec<u8>]) -> Vec<Coded> {
    f.iter().map(|d| Coded { dst: false, data: d.clone() }).collect()
}

/// 沒有壓縮的 DSF，給同一段聲音的對照用。
pub fn dsf(frames: &[Vec<u8>]) -> Vec<u8> {
    let all = frames.concat();
    let bits = all.len() as u64 / 2 * 8;
    let mut body = Vec::new();
    for block in all.chunks(8192) {
        for c in 0..2 {
            let mut one: Vec<u8> = block.iter().skip(c).step_by(2).map(|b| b.reverse_bits()).collect();
            one.resize(4096, 0x96);
            body.extend(one);
        }
    }
    let mut h = b"DSD ".to_vec();
    for x in [28u64, 92 + body.len() as u64, 0] {
        h.extend(x.to_le_bytes());
    }
    h.extend(b"fmt ");
    h.extend(52u64.to_le_bytes());
    for x in [1u32, 0, 2, 2, 2_822_400, 1] {
        h.extend(x.to_le_bytes());
    }
    h.extend(bits.to_le_bytes());
    h.extend(4096u32.to_le_bytes());
    h.extend([0; 4]);
    h.extend(b"data");
    h.extend((12 + body.len() as u64).to_le_bytes());
    h.extend(body);
    h
}

pub fn write(p: &Path, b: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b).unwrap();
}
