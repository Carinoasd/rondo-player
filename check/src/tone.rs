//! 自己做的測試音：小聲、柔和。WAV、AIFF、FLAC、DSF 都在這裡寫，不必帶音檔也不必帶編碼器。

use std::f64::consts::TAU;

/// 立體聲兩邊一樣，所以只算一邊
#[derive(Debug, Clone)]
pub struct Pcm {
    pub rate: u32,
    /// 16 或 24
    pub bits: u32,
    pub data: Vec<i32>,
}

impl Pcm {
    pub fn seconds(&self) -> f64 {
        self.data.len() as f64 / self.rate as f64
    }

    /// 原始資料每秒幾個位元組
    pub fn per_second(&self) -> f64 {
        (self.rate * self.bits / 4) as f64
    }

    fn make(rate: u32, bits: u32, seconds: f64, f: impl Fn(f64) -> f64) -> Pcm {
        let full = ((1i64 << (bits - 1)) - 1) as f64;
        let n = (seconds * rate as f64).round() as usize;
        Pcm { rate, bits, data: (0..n).map(|i| (f(i as f64 / rate as f64) * full).round() as i32).collect() }
    }

    /// 從中間切成兩段，接起來和原本一模一樣
    pub fn halves(mut self) -> (Pcm, Pcm) {
        let data = self.data.split_off(self.data.len() / 2);
        let b = Pcm { data, ..self };
        (self, b)
    }
}

/// 每一首不同的小旋律（五聲音階），聽得出換歌了
pub fn melody(which: usize, rate: u32, bits: u32, seconds: f64) -> Pcm {
    const NOTES: [f64; 8] = [261.63, 293.66, 329.63, 392.0, 440.0, 523.25, 587.33, 659.25];
    const SONGS: [[usize; 8]; 6] = [
        [0, 2, 3, 4, 5, 4, 3, 2],
        [4, 3, 2, 0, 2, 3, 4, 5],
        [2, 4, 5, 7, 5, 4, 2, 3],
        [5, 4, 5, 6, 7, 6, 5, 3],
        [3, 0, 2, 3, 5, 3, 4, 2],
        [7, 5, 4, 3, 2, 3, 2, 0],
    ];
    let song = SONGS[which % SONGS.len()];
    let beat = 0.5;
    Pcm::make(rate, bits, seconds, |t| {
        let at = (t / beat) as usize;
        let one = |k: usize| {
            let (age, hz) = (t - k as f64 * beat, NOTES[song[k % 8]]);
            let soft = (age / 0.03).min(1.0) * (-age * 2.5).exp();
            soft * ((TAU * hz * age).sin() + 0.25 * (TAU * hz * 2.0 * age).sin())
        };
        // 上一個音還沒散掉
        let s = one(at) + if at > 0 { one(at - 1) } else { 0.0 } + if at > 1 { one(at - 2) } else { 0.0 };
        0.07 * s * edge(t, seconds)
    })
}

/// 一直連著的和弦。切成兩首時，交界有一點點斷都聽得出來
pub fn pad(rate: u32, bits: u32, seconds: f64) -> Pcm {
    Pcm::make(rate, bits, seconds, |t| {
        let slow = 0.85 + 0.15 * (TAU * 0.25 * t).sin();
        let s: f64 = [220.0, 277.18, 329.63].iter().map(|hz| (TAU * hz * t).sin()).sum();
        0.045 * s * slow * edge(t, seconds)
    })
}

/// 開頭與結尾慢慢進出，不會「啪」一聲
fn edge(t: f64, all: f64) -> f64 {
    (t / 0.3).min((all - t) / 0.3).clamp(0.0, 1.0)
}

fn ints(p: &Pcm, big: bool) -> Vec<u8> {
    let n = (p.bits / 8) as usize;
    let mut b = Vec::with_capacity(p.data.len() * n * 2);
    for v in &p.data {
        let (le, be) = (v.to_le_bytes(), v.to_be_bytes());
        let s = if big { &be[4 - n..] } else { &le[..n] };
        b.extend(s);
        b.extend(s);
    }
    b
}

pub fn wav(p: &Pcm) -> Vec<u8> {
    let data = ints(p, false);
    let frame = p.bits / 4;
    let mut b = Vec::with_capacity(44 + data.len());
    b.extend(b"RIFF");
    b.extend((36 + data.len() as u32).to_le_bytes());
    b.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    b.extend(p.rate.to_le_bytes());
    b.extend((p.rate * frame).to_le_bytes());
    b.extend((frame as u16).to_le_bytes());
    b.extend((p.bits as u16).to_le_bytes());
    b.extend(b"data");
    b.extend((data.len() as u32).to_le_bytes());
    b.extend(data);
    b
}

pub fn aiff(p: &Pcm) -> Vec<u8> {
    let data = ints(p, true);
    let mut b = Vec::with_capacity(54 + data.len());
    b.extend(b"FORM");
    b.extend((46 + data.len() as u32).to_be_bytes());
    b.extend(b"AIFFCOMM\0\0\0\x12\0\x02");
    b.extend((p.data.len() as u32).to_be_bytes());
    b.extend((p.bits as u16).to_be_bytes());
    // 80 位元的浮點數
    let zeros = p.rate.leading_zeros();
    b.extend((16383 + 31 - zeros as u16).to_be_bytes());
    b.extend((((p.rate as u64) << 32) << zeros).to_be_bytes());
    b.extend(b"SSND");
    b.extend((8 + data.len() as u32).to_be_bytes());
    b.extend([0; 8]);
    b.extend(data);
    b
}

/// 一個位元一個位元往後寫
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    hold: u64,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u64, n: u32) {
        if n > 32 {
            self.put(v >> 32, n - 32);
            return self.put(v, 32);
        }
        self.hold = self.hold << n | v & ((1u64 << n) - 1);
        self.n += n;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.hold >> self.n) as u8);
        }
    }

    fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
}

fn crc(b: &[u8], poly: u32, width: u32) -> u32 {
    let top = 1 << (width - 1);
    b.iter().fold(0u32, |mut c, x| {
        c ^= (*x as u32) << (width - 8);
        for _ in 0..8 {
            c = if c & top != 0 { c << 1 ^ poly } else { c << 1 };
        }
        c & ((1u64 << width) - 1) as u32
    })
}

/// 最簡單的 FLAC：每 4096 個取樣一格、固定的二階預測、一個 Rice 參數
pub fn flac(p: &Pcm) -> Vec<u8> {
    const BLOCK: usize = 4096;
    let mut h = Bits::default();
    h.put(0x80, 8);
    h.put(34, 24);
    h.put(BLOCK as u64, 16);
    h.put(BLOCK as u64, 16);
    h.put(0, 24);
    h.put(0, 24);
    h.put(p.rate as u64, 20);
    h.put(1, 3);
    h.put(p.bits as u64 - 1, 5);
    h.put(0, 4);
    h.put(p.data.len() as u64, 32);
    let mut out = b"fLaC".to_vec();
    out.extend(h.out);
    // MD5 全是 0：沒有算
    out.extend([0; 16]);
    for (i, block) in p.data.chunks(BLOCK).enumerate() {
        let mut f = Bits::default();
        f.put(0xfff8, 16);
        f.put(if block.len() == BLOCK { 12 } else { 7 }, 4);
        f.put(match p.rate { 44100 => 9, 48000 => 10, 96000 => 11, 192000 => 3, _ => 0 }, 4);
        f.put(1, 4);
        f.put(if p.bits == 16 { 4 } else { 6 }, 3);
        f.put(0, 1);
        // 第幾格，寫法像 UTF-8；我們的檔案不會超過兩千格
        let mut buf = [0; 4];
        for b in char::from_u32(i as u32).unwrap_or('\0').encode_utf8(&mut buf).bytes() {
            f.put(b as u64, 8);
        }
        if block.len() != BLOCK {
            f.put(block.len() as u64 - 1, 16);
        }
        f.put(crc(&f.out, 7, 8) as u64, 8);
        for _ in 0..2 {
            channel(&mut f, block, p.bits);
        }
        f.align();
        let c = crc(&f.out, 0x8005, 16);
        f.put(c as u64, 16);
        out.extend(f.out);
    }
    out
}

fn channel(f: &mut Bits, b: &[i32], bits: u32) {
    let whole = |v: i32| v as u32 as u64;
    if b.len() < 3 {
        // 太短，原樣放
        f.put(1 << 1, 8);
        b.iter().for_each(|v| f.put(whole(*v), bits));
        return;
    }
    f.put(0b001010 << 1, 8);
    f.put(whole(b[0]), bits);
    f.put(whole(b[1]), bits);
    let rest: Vec<u32> = b.windows(3).map(|w| w[2] - 2 * w[1] + w[0]).map(|r| (r << 1 ^ r >> 31) as u32).collect();
    let mean = rest.iter().map(|r| *r as u64).sum::<u64>() / rest.len() as u64;
    let k = (64 - mean.leading_zeros()).saturating_sub(1).min(30);
    // 大的參數要用另一種寫法
    let long = k > 14;
    f.put(long as u64, 2);
    f.put(0, 4);
    f.put(k as u64, if long { 5 } else { 4 });
    for r in rest {
        let mut q = r >> k;
        while q >= 32 {
            f.put(0, 32);
            q -= 32;
        }
        f.put(1, q + 1);
        f.put(r as u64 & ((1 << k) - 1), k);
    }
}

/// DSD64 的 DSF：把同一段音樂用二階的調變器變成一個位元
pub fn dsf(which: usize, seconds: f64) -> Vec<u8> {
    const BLOCK: usize = 4096;
    let low = melody(which, 44100, 24, seconds);
    let samples = low.data.len() as u64 * 64;
    let full = (1 << 23) as f64;
    let (mut a, mut b) = (0.0f64, 0.0f64);
    let mut one = Vec::with_capacity(samples as usize / 8);
    for (i, v) in low.data.iter().enumerate() {
        let (from, to) = (*v as f64 / full, low.data.get(i + 1).map_or(0.0, |n| *n as f64 / full));
        for k in 0..8 {
            let mut byte = 0u8;
            for bit in 0..8 {
                // DSD 的 0 dB 是一半的調變
                let x = 0.5 * (from + (to - from) * (k * 8 + bit) as f64 / 64.0);
                let y = if b >= 0.0 { 1.0 } else { -1.0 };
                a += 0.5 * (x - y);
                b += 0.5 * (a - y);
                byte |= u8::from(y > 0.0) << bit;
            }
            one.push(byte);
        }
    }
    // 不滿一格的補上 DSD 的無聲
    one.resize(one.len().next_multiple_of(BLOCK), 0x69);
    let data = one.len() as u64 * 2;
    let mut out = Vec::with_capacity(92 + data as usize);
    out.extend(b"DSD ");
    out.extend(28u64.to_le_bytes());
    out.extend((92 + data).to_le_bytes());
    out.extend(0u64.to_le_bytes());
    out.extend(b"fmt ");
    out.extend(52u64.to_le_bytes());
    for v in [1u32, 0, 2, 2, 2_822_400, 1] {
        out.extend(v.to_le_bytes());
    }
    out.extend(samples.to_le_bytes());
    out.extend((BLOCK as u32).to_le_bytes());
    out.extend([0; 4]);
    out.extend(b"data");
    out.extend((12 + data).to_le_bytes());
    for c in one.chunks(BLOCK) {
        out.extend(c);
        out.extend(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// 用 ffmpeg 解開，和原本的比；沒有 ffmpeg 就略過
    fn decode(name: &str, b: &[u8], args: &[&str]) -> Option<Vec<u8>> {
        let at = std::env::temp_dir().join(format!("rondo-check-{}-{name}", std::process::id()));
        std::fs::write(&at, b).unwrap();
        let out = Command::new("ffmpeg").args(["-v", "error", "-xerror", "-i"]).arg(&at).args(args).arg("-").output();
        let _ = std::fs::remove_file(&at);
        let Ok(out) = out else {
            eprintln!("沒有 ffmpeg，略過");
            return None;
        };
        assert!(out.status.success() && out.stderr.is_empty(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        Some(out.stdout)
    }

    #[test]
    fn same_after_decoding() {
        for (rate, bits) in [(44100, 16), (96000, 24), (192000, 24)] {
            for p in [melody(1, rate, bits, 1.7), pad(rate, bits, 1.0)] {
                let fmt = if bits == 16 { "s16le" } else { "s24le" };
                let codec = format!("pcm_{fmt}");
                for (name, b) in [("a.wav", wav(&p)), ("a.aiff", aiff(&p)), ("a.flac", flac(&p))] {
                    if let Some(got) = decode(name, &b, &["-f", fmt, "-c:a", &codec]) {
                        assert!(got == ints(&p, false), "{name} {rate}/{bits}");
                    }
                }
                let raw = ints(&p, false).len();
                assert!(flac(&p).len() < raw * 3 / 4, "{rate}/{bits} 沒有變小");
            }
        }
    }

    /// 全部都小聲，頭尾是 0
    #[test]
    fn quiet() {
        let all = (0..6).map(|i| melody(i, 44100, 16, 8.0)).chain([pad(96000, 24, 8.0)]);
        for p in all {
            let full = (1i64 << (p.bits - 1)) as f64;
            let top = p.data.iter().map(|v| v.unsigned_abs()).max().unwrap() as f64 / full;
            assert!((0.05..0.2).contains(&top), "{top}");
            assert!(p.data[0] == 0 && p.data.last().unwrap().abs() < 1 << (p.bits - 8));
        }
    }

    #[test]
    fn halves_join() {
        let p = pad(44100, 16, 3.0);
        let (a, b) = p.clone().halves();
        assert_eq!([a.data, b.data].concat(), p.data);
    }

    /// DSF 解回來要和原本的旋律一樣，不是雜音
    #[test]
    fn dsd_is_music() {
        let Some(got) = decode("a.dsf", &dsf(2, 2.0), &["-af", "lowpass=8000:p=2,lowpass=8000:p=2", "-ar", "44100", "-ac", "1", "-f", "f32le"]) else { return };
        let got: Vec<f64> = got.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64).collect();
        let want: Vec<f64> = melody(2, 44100, 24, 2.0).data.iter().map(|v| *v as f64 / (1 << 23) as f64).collect();
        // 濾波會晚幾個取樣，找最合的
        let best = (0..60)
            .map(|d| {
                let pairs = || want.iter().zip(&got[d..]);
                let (xy, xx, yy) = pairs().fold((0.0, 0.0, 0.0), |s, (x, y)| (s.0 + x * y, s.1 + x * x, s.2 + y * y));
                (xy / (xx * yy).sqrt(), (yy / xx).sqrt())
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .unwrap();
        assert!(best.0 > 0.98, "{best:?}");
        // 大小差不多：ffmpeg 解 DSD 時 0 dB 就是一半的調變或全部，兩種都收
        assert!((0.4..1.3).contains(&best.1), "{best:?}");
    }
}
