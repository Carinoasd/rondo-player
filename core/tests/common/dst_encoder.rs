//! 測試用的 DST 編碼器：重點是把格式的每一種寫法都用到，不是壓得最小。
//! 別的測試可以用 `#[path = "common/dst_encoder.rs"] mod dst_encoder;` 引用。
//!
//! 刻意寫得直接（一次一個位元、一個一個係數相加），和解碼器用不同的算法，才有對照的意義。
#![allow(dead_code)]
use fastrand::Rng;

pub const FRAME: usize = 4704;

/// 一格交錯的 DSD 編成一格 DST。同樣的 `seed` 一定得到同樣的結果；不同的 `seed` 會用到不同的寫法。
pub fn encode(dsd: &[u8], channels: usize, seed: u64) -> Vec<u8> {
    encode_with(dsd, channels, &Plan::random(channels, seed, true))
}

/// 每個聲道的區段：各段長度（位元組），以及各段用第幾個濾波器或機率表。
#[derive(Clone, Debug, PartialEq)]
pub struct Cut {
    /// 長度的單位；只有一段時沒有作用。
    pub unit: usize,
    pub lens: Vec<Vec<usize>>,
    pub maps: Vec<Vec<usize>>,
    /// 各聲道相同時，區段與對應要不要只寫一次。
    pub share: (bool, bool),
}

/// 係數怎麼寫：照寫，或第幾種預測加 Rice 的位元數。
pub type Coding = Option<(usize, u32)>;

#[derive(Clone, Debug)]
pub struct Plan {
    /// 不壓縮。
    pub plain: bool,
    pub filters: Cut,
    pub tables: Cut,
    /// 兩者相同時，區段與對應要不要只寫一次。
    pub share: (bool, bool),
    pub half: Vec<bool>,
    /// 每個濾波器：長度、是不是亂數係數、寫法。
    pub orders: Vec<(usize, bool, Coding)>,
    /// 每張機率表：長度、寫法。長度 1 的固定是 1/2，不寫內容。
    pub sizes: Vec<(usize, Coding)>,
    /// 長度 1 的機率表照樣寫出內容（FFmpeg 的讀法）。
    pub write_single: bool,
    /// 算術編碼結尾的零位元組省略不寫。
    pub trim: bool,
}

impl Plan {
    /// 最簡單的：整格一個濾波器、一張機率表，各聲道共用。
    pub fn simple(channels: usize) -> Self {
        let cut = Cut { unit: 1, lens: vec![vec![FRAME]; channels], maps: vec![vec![0]; channels], share: (true, true) };
        Self {
            plain: false,
            filters: cut.clone(),
            tables: cut,
            share: (true, true),
            half: vec![true; channels],
            orders: vec![(32, false, Some((1, 4)))],
            sizes: vec![(32, Some((0, 2)))],
            write_single: false,
            trim: false,
        }
    }

    /// `segments` 為 false 時每個聲道只有一段（也都寫成「共用」），不用長度 1 的機率表，FFmpeg 才讀得懂。
    pub fn random(channels: usize, seed: u64, segments: bool) -> Self {
        let r = &mut Rng::with_seed(seed);
        let (filters, mut tables) = (Cut::random(channels, r, segments, 4, 128), Cut::random(channels, r, segments, 8, 4));
        let share = (!segments || r.bool(), r.bool());
        if share.0 {
            tables.unit = filters.unit;
            tables.lens = filters.lens.clone();
            tables.share.0 = filters.share.0;
        }
        if share.1 {
            tables.maps = filters.maps.clone();
        }
        if share.0 && !share.1 || tables.lens.iter().zip(&tables.maps).any(|(a, b)| a.len() != b.len()) {
            tables.renumber(r);
        }
        let coding = |r: &mut Rng| r.bool().then(|| (r.usize(0..3), r.u32(0..8)));
        let count = |c: &Cut| c.maps.iter().flatten().max().unwrap() + 1;
        let orders = (0..count(&filters))
            .map(|_| {
                let n = if r.bool() { 1 + r.usize(0..128) } else { *r.choice(&[1, 2, 3, 7, 8, 9, 16, 32, 64, 127, 128]).unwrap() };
                (n, r.u8(0..4) == 0, coding(r))
            })
            .collect();
        let low = if segments { 1 } else { 2 };
        let sizes = (0..count(&tables)).map(|_| (r.usize(low..=64), coding(r))).collect();
        Self {
            plain: r.u8(0..32) == 0,
            filters,
            tables,
            share,
            half: (0..channels).map(|_| r.bool()).collect(),
            orders,
            sizes,
            write_single: false,
            trim: r.bool(),
        }
    }
}

impl Cut {
    fn random(channels: usize, r: &mut Rng, segments: bool, most: usize, least: usize) -> Self {
        let unit = *r.choice(&[1, 2, 3, 7, 16, 40, 128, 500, 1500]).unwrap();
        let step = least.div_ceil(unit) * unit;
        let one = |r: &mut Rng| {
            let (mut lens, mut left) = (Vec::new(), FRAME);
            let n = if segments { r.usize(1..=most) } else { 1 };
            while lens.len() + 1 < n && left >= step + least {
                let max = (left - least - step) / unit;
                let max = if r.bool() { max } else { max / most };
                let len = step + r.usize(0..=max) * unit;
                lens.push(len);
                left -= len;
            }
            lens.push(left);
            lens
        };
        let same = r.bool();
        let first = one(r);
        let lens = (0..channels).map(|_| if same { first.clone() } else { one(r) }).collect();
        let mut cut = Self { unit, lens, maps: Vec::new(), share: (!segments || r.u8(0..4) > 0, r.u8(0..4) > 0) };
        cut.renumber(r);
        cut
    }

    /// 重新決定每一段用第幾個；號碼依第一次出現的順序，總共不超過聲道數的兩倍。
    fn renumber(&mut self, r: &mut Rng) {
        let (mut count, most, same) = (0, self.lens.len() * 2, r.bool());
        let mut maps: Vec<Vec<usize>> = Vec::new();
        for lens in &self.lens {
            if same && maps.first().is_some_and(|m| m.len() == lens.len()) {
                maps.push(maps[0].clone());
                continue;
            }
            let one = lens.iter().map(|_| {
                let i = r.usize(0..=count).min(most - 1);
                count = count.max(i + 1);
                i
            });
            maps.push(one.collect());
        }
        self.maps = maps;
    }

    /// 這個位元組在第幾個。
    fn at(&self, channel: usize, mut byte: usize) -> usize {
        for (len, i) in self.lens[channel].iter().zip(&self.maps[channel]) {
            if byte < *len {
                return *i;
            }
            byte -= len;
        }
        unreachable!()
    }
}

/// 一次寫一個位元，每個位元佔一格。
#[derive(Default)]
struct Bits(Vec<bool>);

impl Bits {
    fn put(&mut self, v: usize, n: u32) {
        assert!(v < 1 << n, "{v} 放不進 {n} 個位元");
        self.0.extend((0..n).rev().map(|i| v >> i & 1 == 1));
    }

    /// 0 到 `max` 的數。
    fn upto(&mut self, v: usize, max: usize) {
        self.put(v, if max == 0 { 0 } else { max.ilog2() + 1 });
    }

    fn segments(&mut self, cut: &Cut, least: usize) {
        let same = cut.share.0 && cut.lens.iter().all(|l| *l == cut.lens[0]);
        self.put(same as usize, 1);
        let mut told = false;
        for lens in cut.lens.iter().take(if same { 1 } else { usize::MAX }) {
            let mut left = FRAME - least;
            for len in &lens[..lens.len() - 1] {
                self.put(0, 1);
                if !std::mem::replace(&mut told, true) {
                    self.upto(cut.unit, FRAME - least);
                }
                self.upto(len / cut.unit, left / cut.unit);
                left -= len;
            }
            self.put(1, 1);
        }
    }

    fn mapping(&mut self, cut: &Cut) {
        let same = cut.share.1 && cut.maps.iter().all(|m| *m == cut.maps[0]);
        self.put(same as usize, 1);
        let mut count = 0;
        for i in cut.maps.iter().take(if same { 1 } else { usize::MAX }).flatten() {
            if count > 0 {
                self.upto(*i, count);
            }
            count = count.max(i + 1);
        }
    }

    fn coefficients(&mut self, v: &[i32], coding: Coding, guess: [&[i32]; 3], width: u32, offset: i32) {
        let plain = |b: &mut Self, c: i32| b.put(((c - offset) & ((1 << width) - 1)) as usize, width);
        let Some((method, low)) = coding.filter(|(m, _)| *m < v.len()) else {
            self.put(0, 1);
            v.iter().for_each(|c| plain(self, *c));
            return;
        };
        self.put(1, 1);
        self.put(method, 2);
        v[..=method].iter().for_each(|c| plain(self, *c));
        self.put(low as usize, 3);
        for i in method + 1..v.len() {
            let sum: i32 = guess[method].iter().enumerate().map(|(k, g)| g * v[i - 1 - k]).sum();
            let diff = v[i] + (sum + 4).div_euclid(8);
            let n = diff.unsigned_abs() as usize;
            self.0.extend(std::iter::repeat_n(false, n >> low));
            self.put(1, 1);
            self.put(n & ((1 << low) - 1), low);
            if diff != 0 {
                self.put((diff < 0) as usize, 1);
            }
        }
    }
}

/// 算術編碼：區間 [low, low + range)，猜對在下面。進位往回加到已經寫出去的位元。
struct Coder {
    out: Vec<bool>,
    low: u32,
    range: u32,
}

impl Coder {
    fn bit(&mut self, right: bool, odds: u32) {
        let wrong = (self.range >> 8 | self.range >> 7 & 1) * odds;
        if right {
            self.range -= wrong;
        } else {
            self.low += self.range - wrong;
            self.range = wrong;
            if self.low >= 4096 {
                self.low -= 4096;
                for b in self.out.iter_mut().rev() {
                    *b = !*b;
                    if *b {
                        break;
                    }
                }
            }
        }
        while self.range < 2048 {
            self.out.push(self.low >= 2048);
            self.low = self.low * 2 % 4096;
            self.range *= 2;
        }
    }
}

pub fn encode_with(dsd: &[u8], channels: usize, plan: &Plan) -> Vec<u8> {
    assert_eq!(dsd.len(), FRAME * channels);
    if plan.plain {
        return [&[0][..], dsd].concat();
    }
    // 每個聲道的 ±1，前面先放假裝播過的 128 個位元（最新的是 0）
    let sound: Vec<Vec<i32>> = (0..channels)
        .map(|c| {
            let past = (0..128).map(|i| if i % 2 == 0 { 1 } else { -1 });
            let bits = (0..FRAME * 8).map(|i| (dsd[i / 8 * channels + c] >> (7 - i % 8) & 1) as i32 * 2 - 1);
            past.chain(bits).collect()
        })
        .collect();

    let filters: Vec<Vec<i32>> = plan.orders.iter().enumerate().map(|(i, o)| design(&sound, &plan.filters, i, *o)).collect();
    // 預測和；猜的是不是 1、離零多遠
    let guess: Vec<Vec<i32>> = (0..channels)
        .map(|c| {
            (0..FRAME * 8)
                .map(|i| {
                    let f = &filters[plan.filters.at(c, i / 8)];
                    let past = &sound[c][i + 128 - f.len()..i + 128];
                    f.iter().rev().zip(past).map(|(f, x)| f * x).sum()
                })
                .collect()
        })
        .collect();
    let right = |c: usize, i: usize| (guess[c][i] >= 0) == (sound[c][i + 128] == 1);

    // 照實際猜錯的比例定機率表
    let mut seen: Vec<Vec<(u32, u32)>> = plan.sizes.iter().map(|(n, _)| vec![(0, 0); *n]).collect();
    let slot = |c: usize, i: usize| {
        let t = plan.tables.at(c, i / 8);
        (t, (guess[c][i].unsigned_abs() as usize / 8).min(plan.sizes[t].0 - 1))
    };
    for c in 0..channels {
        for i in 0..FRAME * 8 {
            let (t, s) = slot(c, i);
            seen[t][s].0 += !right(c, i) as u32;
            seen[t][s].1 += 1;
        }
    }
    let mut tables: Vec<Vec<i32>> = Vec::new();
    for t in &seen {
        tables.push(t.iter().map(|(bad, all)| ((bad * 256 + all / 2) / (*all).max(1)).clamp(1, 128) as i32).collect());
    }
    for (t, (n, _)) in tables.iter_mut().zip(&plan.sizes) {
        if *n == 1 && !plan.write_single {
            t[0] = 128;
        }
    }

    let mut b = Bits::default();
    b.put(1, 1);
    let same = plan.share.0 && plan.filters.lens == plan.tables.lens;
    b.put(same as usize, 1);
    b.segments(&plan.filters, 128);
    if !same {
        b.segments(&plan.tables, 4);
    }
    let same = plan.share.1 && plan.filters.maps == plan.tables.maps;
    b.put(same as usize, 1);
    b.mapping(&plan.filters);
    if !same {
        b.mapping(&plan.tables);
    }
    plan.half.iter().for_each(|h| b.put(*h as usize, 1));
    for (f, (n, _, coding)) in filters.iter().zip(&plan.orders) {
        b.put(n - 1, 7);
        b.coefficients(f, *coding, [&[-8], &[-16, 8], &[-9, -5, 6]], 9, 0);
    }
    for (t, (n, coding)) in tables.iter().zip(&plan.sizes) {
        b.put(n - 1, 6);
        if *n > 1 || plan.write_single {
            b.coefficients(t, *coding, [&[-8], &[-16, 8], &[-24, 24, -8]], 7, 1);
        }
    }

    // 第一個位元固定是零，留給進位
    b.put(0, 1);
    let head = b.0.len().div_ceil(8);
    let mut coder = Coder { out: b.0, low: 0, range: 4095 };
    let first = filters[0][0] as u32;
    let odds = (0..7).map(|i| (first >> i & 1) << (6 - i)).sum::<u32>() + 1;
    coder.bit(true, odds);
    for i in 0..FRAME * 8 {
        for c in 0..channels {
            let half = plan.half[c] && i < filters[plan.filters.maps[c][0]].len();
            let (t, s) = slot(c, i);
            coder.bit(right(c, i), if half { 128 } else { tables[t][s] as u32 });
        }
    }
    let mut b = Bits(coder.out);
    b.put(coder.low as usize, 12);
    let mut out: Vec<u8> = b.0.chunks(8).map(|c| c.iter().enumerate().map(|(i, b)| (*b as u8) << (7 - i)).sum()).collect();
    while plan.trim && out.len() > head && out.last() == Some(&0) {
        out.pop();
    }
    out
}

/// 用到第 `index` 個濾波器的那些段，一起求線性預測的係數（自相關、Levinson 遞迴）。
fn design(sound: &[Vec<i32>], cut: &Cut, index: usize, (order, wild, _): (usize, bool, Coding)) -> Vec<i32> {
    if wild {
        let mut r = Rng::with_seed((index * 1000 + order) as u64);
        let most = *r.choice(&[3, 40, 255]).unwrap();
        return (0..order).map(|_| r.i32(-most - 1..=most)).collect();
    }
    let mut auto = vec![0f64; order + 1];
    for (c, x) in sound.iter().enumerate() {
        let mut start = 128;
        for (len, i) in cut.lens[c].iter().zip(&cut.maps[c]) {
            // 看開頭一小段就夠準
            let end = start + (len * 8).min(8192);
            if *i == index {
                for (lag, a) in auto.iter_mut().enumerate() {
                    let now = &x[start..end];
                    let then = &x[start - lag.min(128)..end - lag.min(128)];
                    *a += now.iter().zip(then).map(|(a, b)| a * b).sum::<i32>() as f64;
                }
            }
            start += len * 8;
        }
    }
    let mut left = auto[0] * 1.0001 + 1.0;
    let mut coef: Vec<f64> = Vec::new();
    for m in 0..order {
        let k = (auto[m + 1] - coef.iter().zip(auto[1..=m].iter().rev()).map(|(c, a)| c * a).sum::<f64>()) / left;
        let back: Vec<f64> = coef.iter().rev().copied().collect();
        coef.iter_mut().zip(back).for_each(|(c, b)| *c -= k * b);
        coef.push(k);
        left *= 1.0 - k * k;
    }
    let top = coef.iter().fold(1.0f64, |m, c| m.max(c.abs()));
    coef.iter().map(|c| (c / top * 200.0).round().clamp(-256.0, 255.0) as i32).collect()
}

/// 測試用的聲音：`frames` 格交錯的 DSD。照 `seed` 是正弦波（二階 delta-sigma）、雜訊、靜音或固定的圖樣。
pub fn sound(channels: usize, frames: usize, seed: u64) -> Vec<u8> {
    let r = &mut Rng::with_seed(seed ^ 0x5a5a);
    let mut out = vec![0u8; FRAME * channels * frames];
    for c in 0..channels {
        let kind = r.u8(0..8);
        let (step, loud, fixed) = (r.f64() * 0.02 + 0.0005, r.f64() * 0.5, r.u8(..));
        let (mut a, mut b, mut last) = (0.0, 0.0, 1.0);
        for i in 0..FRAME * frames {
            let byte = match kind {
                0 => r.u8(..),
                1 => 0x69,
                2 => fixed,
                _ => (0..8).fold(0, |v, k| {
                    a += loud * (step * (i * 8 + k) as f64).sin() - last;
                    b += a - 2.0 * last + r.f64() * 0.1;
                    last = if b >= 0.0 { 1.0 } else { -1.0 };
                    v << 1 | (last > 0.0) as u8
                }),
            };
            out[i * channels + c] = byte;
        }
    }
    out
}
