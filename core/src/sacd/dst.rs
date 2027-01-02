//! DST 解壓縮：把一格（1/75 秒）壓縮過的 DSD 還原成原本的位元。
//!
//! 格式是 ISO/IEC 14496-3 Subpart 10。每個位元先由前面最多 128 個位元預測，再用算術編碼記下「猜對了沒有」；
//! 預測濾波器與機率表都寫在格子開頭，可以依聲道、依區段換用不同的一組。
//!
//! 內容不可信：表頭每一欄都檢查，讀過頭就是錯；後面的算術編碼不管是什麼資料都剛好解出一格就停。
//!
//! 預測和 = Σ ±係數 = 2 ×（正負號相符的係數絕對值總和）− 全部絕對值總和。查表只加前面那一項，
//! 一定介於 0 與 32768 之間，所以四個 16 位元的和可以擠在一個 u64 裡同時相加，不會互相進位。
pub type Result<T> = std::result::Result<T, String>;

/// 一格裡每個聲道的位元組數：588 × 64 ÷ 8。
pub const FRAME: usize = 4704;

const CHANNELS: usize = 6;
/// 每個聲道最多幾個區段，以及一段至少幾個位元組（決定長度欄位的寬度）：濾波器、機率表。
const FILTER_SEGS: (usize, usize) = (4, 128);
const TABLE_SEGS: (usize, usize) = (8, 4);
/// 係數預測表：前幾個係數照寫，後面的只寫和預測的差（單位 1/8）。
const FILTER_GUESS: [&[i32]; 3] = [&[-8], &[-16, 8], &[-9, -5, 6]];
const TABLE_GUESS: [&[i32]; 3] = [&[-8], &[-16, 8], &[-24, 24, -8]];
/// 每一格開始前假裝播過的位元。
const PAST: u128 = 0xaaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa;

/// 錯誤只給除錯用，畫面上看不到，所以不必翻譯。
/// 每一格都能單獨解開，沒有前後關係。
pub struct Decoder {
    channels: usize,
    filters: Vec<Filter>,
}

impl Decoder {
    pub fn new(channels: usize) -> Self {
        Self { channels, filters: Vec::new() }
    }

    /// `out` 剛好 `FRAME * channels` 個位元組：各聲道輪流一個位元組，先播的位元在高位（和 DSDIFF 相同）。
    /// 內容不可信：任何壞資料都只能回傳 `Err`，不能當掉、不能跑太久。
    pub fn frame(&mut self, data: &[u8], out: &mut [u8]) -> Result<()> {
        if !(1..=CHANNELS).contains(&self.channels) || out.len() != FRAME * self.channels {
            return Err("DST: channels".into());
        }
        let first = *data.first().ok_or("DST: empty")?;
        if first & 0x80 == 0 {
            // 沒有壓縮：一個旗標、一個不看的位元、六個保留位元，後面就是原本的資料
            let raw = data.get(1..=out.len()).ok_or("DST: truncated")?;
            if first & 0x3f != 0 {
                return Err("DST: reserved bits".into());
            }
            out.copy_from_slice(raw);
            return Ok(());
        }
        // 只有一格的機率表有兩種讀法：固定 1/2 而不寫內容，或照樣寫出來（FFmpeg 的讀法）。
        // 先照第一種；資料沒有剛好用完才試第二種，第二種剛好用完就算它對。
        let exact = |used: usize| used.abs_diff(data.len() * 8) <= 32;
        let head = Head::read(data, self.channels, true);
        let first = head.as_ref().map(|h| exact(self.bits(data, h, out)));
        if matches!((&head, &first), (Ok(h), Ok(exact)) if !h.single || *exact) {
            return Ok(());
        }
        if let Ok(h) = Head::read(data, self.channels, false) {
            let mut other = vec![0; out.len()];
            if h.single && (exact(self.bits(data, &h, &mut other)) || first.is_err()) {
                out.copy_from_slice(&other);
                return Ok(());
            }
        }
        head.map(|_| ())
    }

    /// 算術解碼整格，傳回用掉的位元數。資料不夠時當作後面都是零（編碼器可以省略結尾的零）。
    fn bits(&mut self, data: &[u8], head: &Head, out: &mut [u8]) -> usize {
        self.filters.resize_with(self.filters.len().max(head.filters.len()), Filter::default);
        for (f, c) in self.filters.iter_mut().zip(&head.filters) {
            f.set(c);
        }
        let mut dec = Arith::new(data, head.at);
        // 第一個解出來的位元沒有用途，機率取自第一個係數的低 7 位元倒過來
        dec.bit((head.filters[0][0] as u8 & 0x7f).reverse_bits() as u32 / 2 + 1);

        // 每種聲道數各編一份，內圈才能展開
        match self.channels {
            1 => run::<1>(&self.filters, head, dec, out),
            2 => run::<2>(&self.filters, head, dec, out),
            3 => run::<3>(&self.filters, head, dec, out),
            4 => run::<4>(&self.filters, head, dec, out),
            5 => run::<5>(&self.filters, head, dec, out),
            _ => run::<6>(&self.filters, head, dec, out),
        }
    }
}

fn run<const N: usize>(filters: &[Filter], head: &Head, mut dec: Arith, out: &mut [u8]) -> usize {
    let mut past = [PAST; N];
    let mut filter: [&Filter; N] = [&filters[0]; N];
    let mut table: [&[u8; 64]; N] = [&head.tables[0]; N];
    // 設了 half-probability 的聲道，開頭「第一個濾波器的長度」那麼多個位元固定用 1/2
    let half: [usize; N] = std::array::from_fn(|c| if head.half[c] { head.filters[head.filter_map[c][0].1].len() } else { 0 });
    let (mut next_f, mut next_t) = ([0; N], [0; N]);

    for (at, bytes) in out.as_chunks_mut::<N>().0.iter_mut().enumerate() {
        let mut sum = [[0u64; 2]; N];
        for c in 0..N {
            if let Some(&(start, i)) = head.filter_map[c].get(next_f[c]) {
                if start == at {
                    (filter[c], next_f[c]) = (&filters[i], next_f[c] + 1);
                }
            }
            if let Some(&(start, i)) = head.table_map[c].get(next_t[c]) {
                if start == at {
                    (table[c], next_t[c]) = (&head.tables[i], next_t[c] + 1);
                }
            }
            sum[c] = filter[c].sum(past[c]);
        }
        // 這個位元組已經解出來的部分，最前面多一個 1 當記號
        let mut now = [1usize; N];
        for i in 0..8 {
            for c in 0..N {
                let f = filter[c];
                let x = (sum[c][i >> 2] >> ((i & 3) * 16)) as u16 as i32 + f.near[now[c] & 255] as i32;
                let guess = 2 * x - f.all;
                let odds = if at * 8 + i < half[c] { 128 } else { table[c][(guess.unsigned_abs() as usize >> 3).min(63)] };
                let right = dec.bit(odds as u32);
                now[c] = now[c] << 1 | (right ^ (guess < 0)) as usize;
            }
        }
        for c in 0..N {
            bytes[c] = now[c] as u8;
            past[c] = past[c] << 8 | bytes[c] as u128;
        }
    }
    dec.used()
}

/// 展開成表格的預測濾波器。
struct Filter {
    /// `far[k][b]`：往前第 k 個完整位元組是 b 時，對接下來 8 個位元的預測各加多少。
    far: Vec<[[u64; 2]; 256]>,
    /// 正在解的位元組裡，已經解出來的位元加多少；下標最高位是記號。
    near: [u16; 256],
    /// 係數絕對值的總和。
    all: i32,
}

impl Default for Filter {
    fn default() -> Self {
        Self { far: Vec::new(), near: [0; 256], all: 0 }
    }
}

impl Filter {
    fn set(&mut self, coef: &[i32]) {
        // 往前第 j 個位元（0 是最新的）是 0 或 1 時加多少
        let add = |j: usize, one: bool| coef.get(j).filter(|c| (**c > 0) == one).map_or(0, |c| c.unsigned_abs() as u64);
        self.all = coef.iter().map(|c| c.abs()).sum();
        self.far.resize(coef.len().div_ceil(8), [[0; 2]; 256]);
        for (k, page) in self.far.iter_mut().enumerate() {
            let row = |p: usize, one: bool| {
                let mut r = [0u64; 2];
                for i in 0..8 {
                    r[i >> 2] |= add(k * 8 + p + i, one) << ((i & 3) * 16);
                }
                r
            };
            let zero: [_; 8] = std::array::from_fn(|p| row(p, false));
            let one: [_; 8] = std::array::from_fn(|p| row(p, true));
            page[0] = zero.iter().fold([0; 2], |s, r| [s[0] + r[0], s[1] + r[1]]);
            for b in 1..256usize {
                let (p, from) = (b.trailing_zeros() as usize, page[b & (b - 1)]);
                page[b] = std::array::from_fn(|w| from[w] - zero[p][w] + one[p][w]);
            }
        }
        for (b, near) in self.near.iter_mut().enumerate().skip(1) {
            *near = (0..b.ilog2() as usize).map(|p| add(p, b >> p & 1 == 1) as u16).sum();
        }
    }

    #[inline(always)]
    fn sum(&self, past: u128) -> [u64; 2] {
        let mut s = [0u64; 2];
        for (page, b) in self.far.iter().zip(past.to_le_bytes()) {
            let r = &page[b as usize];
            s[0] += r[0];
            s[1] += r[1];
        }
        s
    }
}

/// 12 位元的算術解碼器。`code` 的最高 12 位元是標準裡的 C，後面接著還沒用到的資料。
struct Arith<'a> {
    data: &'a [u8],
    at: usize,
    code: u64,
    /// `code` 裡有幾個位元是真的讀進來的。
    have: u32,
    range: u32,
}

impl<'a> Arith<'a> {
    fn new(data: &'a [u8], bit: usize) -> Self {
        let mut a = Self { data, at: bit / 8, code: 0, have: 0, range: 4095 };
        a.fill();
        let skip = (bit % 8) as u32;
        a.code <<= skip;
        a.have -= skip;
        a
    }

    #[inline(always)]
    fn fill(&mut self) {
        let word = match self.data.get(self.at..self.at + 8) {
            Some(b) => u64::from_be_bytes(b.try_into().unwrap_or_default()),
            None => self.tail(),
        };
        // 多放進去的零頭之後會用同樣的值再放一次，不影響結果
        self.code |= word >> self.have;
        self.at += (63 - self.have as usize) >> 3;
        self.have |= 56;
    }

    #[cold]
    fn tail(&self) -> u64 {
        let mut b = [0; 8];
        let rest = self.data.get(self.at..).unwrap_or_default();
        b[..rest.len()].copy_from_slice(rest);
        u64::from_be_bytes(b)
    }

    /// `odds`／256 大約是猜錯的機率（1–128）；傳回是不是猜對。
    #[inline(always)]
    fn bit(&mut self, odds: u32) -> bool {
        if self.have < 20 {
            self.fill();
        }
        let wrong = (self.range >> 8 | self.range >> 7 & 1) * odds;
        let right = self.range - wrong;
        let edge = (right as u64) << 52;
        let ok = self.code < edge;
        self.code -= if ok { 0 } else { edge };
        self.range = if ok { right } else { wrong };
        // 補到最高位（第 12 位）是 1；range 不會是 0，最多補 8 位
        let n = self.range.leading_zeros() - 20;
        self.range <<= n;
        self.code <<= n;
        self.have -= n;
        ok
    }

    fn used(&self) -> usize {
        self.at * 8 + 12 - self.have as usize
    }
}

/// 每個聲道的區段：從第幾個位元組開始、用第幾個濾波器或機率表。
type Map = Vec<Vec<(usize, usize)>>;

/// 格子開頭的全部設定。
struct Head {
    filter_map: Map,
    table_map: Map,
    half: Vec<bool>,
    filters: Vec<Vec<i32>>,
    /// 補到 64 格，超過長度的都用最後一格。
    tables: Vec<[u8; 64]>,
    /// 有沒有只有一格的機率表。
    single: bool,
    /// 算術編碼從第幾個位元開始。
    at: usize,
}

impl Head {
    /// `fixed`：只有一格的機率表不寫內容，固定是 1/2。
    fn read(data: &[u8], channels: usize, fixed: bool) -> Result<Self> {
        let mut r = Bits { data, at: 1 };
        let same = r.flag()?;
        let filter_segs = r.segments(channels, FILTER_SEGS)?;
        let table_segs = if same { filter_segs.clone() } else { r.segments(channels, TABLE_SEGS)? };
        let same = r.flag()?;
        let (filter_map, filters) = r.mapping(&filter_segs)?;
        let (table_map, tables) = if !same {
            r.mapping(&table_segs)?
        } else if filter_segs.iter().zip(&table_segs).all(|(a, b)| a.len() == b.len()) {
            let on = |(s, m): (&Vec<usize>, &Vec<(usize, usize)>)| s.iter().zip(m).map(|(s, m)| (*s, m.1)).collect();
            (table_segs.iter().zip(&filter_map).map(on).collect(), filters)
        } else {
            return Err("DST: segments".into());
        };
        let half = (0..channels).map(|_| r.flag()).collect::<Result<_>>()?;

        let filters = (0..filters)
            .map(|_| {
                let n = r.get(7)? as usize + 1;
                r.coefficients(n, &FILTER_GUESS, |r| Ok((r.get(9)? as i32) << 23 >> 23), -256..256)
            })
            .collect::<Result<_>>()?;
        let mut single = false;
        let tables = (0..tables)
            .map(|_| {
                let n = r.get(6)? as usize + 1;
                single |= n == 1;
                if n == 1 && fixed {
                    return Ok([128; 64]);
                }
                let t = r.coefficients(n, &TABLE_GUESS, |r| Ok(r.get(7)? as i32 + 1), 1..129)?;
                Ok(std::array::from_fn(|i| t[i.min(n - 1)] as u8))
            })
            .collect::<Result<_>>()?;
        if r.flag()? {
            return Err("DST: first arithmetic bit".into());
        }
        Ok(Self { filter_map, table_map, half, filters, tables, single, at: r.at })
    }
}

/// 表頭：高位在前，讀過頭就是錯。
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn flag(&mut self) -> Result<bool> {
        let b = self.data.get(self.at / 8).ok_or("DST: truncated")? >> (7 - self.at % 8) & 1;
        self.at += 1;
        Ok(b == 1)
    }

    fn get(&mut self, n: u32) -> Result<u32> {
        (0..n).try_fold(0, |v, _| Ok(v << 1 | self.flag()? as u32))
    }

    /// 0 到 `max` 的數。
    fn upto(&mut self, max: usize) -> Result<usize> {
        Ok(self.get(usize::BITS - max.leading_zeros())? as usize)
    }

    /// 每個聲道各區段從第幾個位元組開始。長度以 `unit` 為單位，`unit` 全部聲道只寫一次；最後一段不寫長度。
    fn segments(&mut self, channels: usize, (most, least): (usize, usize)) -> Result<Vec<Vec<usize>>> {
        let same = self.flag()?;
        let mut unit = 0;
        let mut all = Vec::new();
        for _ in 0..if same { 1 } else { channels } {
            let mut starts = vec![0];
            let mut left = FRAME - least;
            while !self.flag()? {
                if unit == 0 {
                    unit = self.upto(FRAME - least)?;
                }
                if starts.len() == most || !(1..=FRAME - least).contains(&unit) {
                    return Err("DST: segment".into());
                }
                let len = self.upto(left / unit)? * unit;
                if len == 0 || len > left {
                    return Err("DST: segment length".into());
                }
                left -= len;
                starts.push(FRAME - least - left);
            }
            all.push(starts);
        }
        all.resize(channels, all[0].clone());
        Ok(all)
    }

    /// 每一段用第幾個；號碼依第一次出現的順序編，所以最多比用過的多一。也傳回總共有幾個。
    fn mapping(&mut self, segs: &[Vec<usize>]) -> Result<(Map, usize)> {
        let same = self.flag()?;
        if same && segs.iter().any(|s| s.len() != segs[0].len()) {
            return Err("DST: segments".into());
        }
        let mut count = 0;
        let mut map = Map::new();
        for (c, starts) in segs.iter().enumerate() {
            let mut one = Vec::new();
            for (s, start) in starts.iter().enumerate() {
                let i = if same && c > 0 { map[0][s].1 } else if count == 0 { 0 } else { self.upto(count)? };
                if i > count {
                    return Err("DST: mapping".into());
                }
                count = count.max(i + 1);
                one.push((*start, i));
            }
            map.push(one);
        }
        Ok((map, count))
    }

    /// 一個濾波器或一張機率表：全部照寫，或是只照寫前幾個、其餘用前面的預測再加上 Rice 編碼的差。
    fn coefficients(
        &mut self,
        n: usize,
        guess: &[&[i32]; 3],
        plain: impl Fn(&mut Self) -> Result<i32>,
        range: std::ops::Range<i32>,
    ) -> Result<Vec<i32>> {
        if !self.flag()? {
            return (0..n).map(|_| plain(self)).collect();
        }
        let guess = *guess.get(self.get(2)? as usize).ok_or("DST: prediction method")?;
        if guess.len() > n {
            return Err("DST: too few coefficients".into());
        }
        let mut v = (0..guess.len()).map(|_| plain(self)).collect::<Result<Vec<_>>>()?;
        let low = self.get(3)?;
        while v.len() < n {
            let sum: i32 = guess.iter().zip(v.iter().rev()).map(|(g, c)| g * c).sum();
            let c = self.rice(low)? - ((sum + 4) >> 3);
            if !range.contains(&c) {
                return Err("DST: coefficient range".into());
            }
            v.push(c);
        }
        Ok(v)
    }

    /// 零的個數是商，接著 `low` 位元的餘數；不是零的再加一個正負號。
    fn rice(&mut self, low: u32) -> Result<i32> {
        let mut n = 0;
        while !self.flag()? {
            n += 1;
            if n > 2048 {
                return Err("DST: coefficient range".into());
            }
        }
        let n = (n << low | self.get(low)?) as i32;
        Ok(if n != 0 && self.flag()? { -n } else { n })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 「0」「1」寫成的位元。
    fn bits(s: &str) -> Vec<u8> {
        let b: Vec<u8> = s.bytes().filter(|b| *b != b' ').map(|b| b - b'0').collect();
        b.chunks(8).map(|c| c.iter().enumerate().map(|(i, b)| b << (7 - i)).sum()).collect()
    }

    /// 美國專利 6348879（Philips 說明 SACD 的區段與對應怎麼寫）的兩個例子。
    #[test]
    fn patent_examples() {
        // 表 2：兩個聲道各自切，單位只寫一次。單位 100；第 0 聲道 10，第 1 聲道 5、7
        let data = bits("0  0 0000001100100 001010 1  0 000101 0 000111 1");
        let mut r = Bits { data: &data, at: 0 };
        assert_eq!(r.segments(2, FILTER_SEGS).unwrap(), [vec![0, 1000], vec![0, 500, 1200]]);
        assert_eq!(r.at, 1 + 1 + 13 + 6 + 1 + 1 + 6 + 1 + 6 + 1);
        // 例 3：七段用 0 0 1 2 3 3 1，共 12 個位元
        let data = bits("0  0 1 10 11 011 001");
        let mut r = Bits { data: &data, at: 0 };
        let (map, count) = r.mapping(&[vec![0, 1, 2, 3], vec![0, 1, 2]]).unwrap();
        let used: Vec<_> = map.iter().flatten().map(|x| x.1).collect();
        assert_eq!((used, count, r.at), (vec![0, 0, 1, 2, 3, 3, 1], 4, 13));
    }
}
