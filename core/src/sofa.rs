//! 耳機模擬喇叭用的 SOFA 檔（頭部相關傳輸函數）：加入時取出前方兩顆喇叭到兩耳的響應，播放時交給 mpv 的 `afir`。
//!
//! 不直接用 ffmpeg 的 `sofalizer` 播放：它會把高解析的歌降到檔案的取樣率、每首歌重讀整個檔案，也不管原始量測
//! 少掉的低音。這裡只在加入時用它讀一次，在另一個用完就結束的 mpv 裡；壞掉的檔案影響不到播放。
use crate::player::{Mpv, SAFE_OPEN};
use rayon::prelude::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::f64::consts::PI;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

type R<T> = Result<T, String>;

/// 檔案的大小上限；常見的在 1 到 60 MB。
pub const SIZE: usize = 100 << 20;
/// 最多留幾個。
pub const MOST: usize = 20;
/// 兩個脈衝隔多久，也是一段響應最長多久。
const GAP: f64 = 1.5;
/// 讀檔最多等這麼久。
const WAIT: Duration = Duration::from_secs(60);
const RATES: [u32; 8] = [44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000];
const BAD: &str = "這個 SOFA 檔不能用，需要耳機用的 HRTF";

/// 從檔案取出來的響應，依序是左喇叭到左耳、左到右、右到左、右到右。
#[derive(Clone, Debug, PartialEq)]
pub struct Sofa {
    pub id: i64,
    pub name: String,
    rate: u32,
    ir: [Vec<f32>; 4],
    /// 為了不破音先降的量，各取樣率幾乎一樣
    db: f64,
}

/// 給某個取樣率用的響應，音量已經調好；`db` 是為了不破音先降的量。
pub struct Built {
    ir: [Vec<f64>; 4],
    pub db: f64,
}

impl Sofa {
    pub fn json(&self) -> Value {
        let b: Vec<u8> = self.ir.iter().flatten().flat_map(|x| x.to_le_bytes()).collect();
        json!({"id": self.id, "name": self.name, "rate": self.rate, "db": self.db, "ir": STANDARD.encode(b)})
    }

    fn parse(v: &Value) -> Option<Self> {
        let b = STANDARD.decode(v["ir"].as_str()?).ok()?;
        let x: Vec<f32> = b.as_chunks().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        let n = x.len() / 4;
        let ir = [0, 1, 2, 3].map(|i| x[i * n..(i + 1) * n].to_vec());
        Some(Self { db: v["db"].as_f64()?, ..Self::checked(v["id"].as_i64()?, v["name"].as_str()?, u32::try_from(v["rate"].as_u64()?).ok()?, ir)? })
    }

    fn checked(id: i64, name: &str, rate: u32, ir: [Vec<f32>; 4]) -> Option<Self> {
        let sound = |x: &Vec<f32>| x.iter().all(|v| v.is_finite()) && x.iter().any(|v| *v != 0.0);
        ((8000..=384_000).contains(&rate) && ir[0].len() <= (GAP * f64::from(rate)) as usize && ir.iter().all(sound)).then(|| Self { id, name: name.into(), rate, ir, db: 0.0 })
    }

    pub fn db(&self) -> f64 {
        self.db
    }

    /// 算出 `rate` 用的響應。
    pub fn build(&self, rate: u32) -> Built {
        let mut h = if self.room() { self.whole(rate) } else { self.head(rate) };
        let n = h[0].len();
        let mut g = h.each_ref().map(|x| fft(x));
        // 音色拉平：左右喇叭一起播一般音樂時的平均頻譜，用一個八度的寬度平滑後反過來補。方向感靠的是兩耳的差別與細節，不受影響
        let power: Vec<f64> = (0..=n / 2).map(|k| [0, 1].map(|e| { let (a, b) = (g[e][k], g[e + 2][k]); a.norm() + b.norm() + a.0 * b.0 + a.1 * b.1 }).iter().sum::<f64>() / 2.0).collect();
        let flat = smooth(&power, 1.0);
        let (top, mid) = (bin(20000.0f64.min(f64::from(self.rate) * 0.45), n, rate), bin(1000.0, n, rate));
        let fix: Vec<f64> = (0..=n / 2).map(|k| (flat[mid] / flat[k.min(top)].max(1e-12)).sqrt().min(30.0) / flat[mid].sqrt()).collect();
        let fix = fft(&least(&fix));
        g.iter_mut().for_each(|x| x.iter_mut().zip(&fix).for_each(|(a, b)| *a = a.mul(*b)));
        // 任何一個頻率都不會超過原本的最大值；瞬間超過的由最後的 `alimiter` 擋住
        let most = (0..=n / 2).flat_map(|k| [0, 1].map(|e| (g[e][k].norm().sqrt()) + g[e + 2][k].norm().sqrt())).fold(0.0, f64::max) * 1.003;
        for (h, g) in h.iter_mut().zip(g) {
            *h = back(g);
            h.iter_mut().for_each(|v| *v /= most);
        }
        trim(&mut h);
        Built { ir: h, db: -20.0 * most.log10() }
    }

    /// 有房間殘響的（響應很長）不能重組，否則殘響會不見。
    fn room(&self) -> bool {
        let x = &self.ir[0];
        let all: f64 = x.iter().map(|v| f64::from(*v).powi(2)).sum();
        let peak = (0..x.len()).max_by(|a, b| x[*a].abs().total_cmp(&x[*b].abs())).unwrap_or(0);
        let late: f64 = x.iter().skip(peak + self.rate as usize / 50).map(|v| f64::from(*v).powi(2)).sum();
        late > all * 1e-3
    }

    /// 原樣換成 `rate`，後面留空給之後的處理。
    fn whole(&self, rate: u32) -> [Vec<f64>; 4] {
        let k = f64::from(rate) / f64::from(self.rate);
        let long = (self.ir[0].len() as f64 * k) as usize + 1;
        let n = (long + size(rate) / 2).next_power_of_two();
        let cut = k.min(1.0);
        let wide = 16.0 / cut;
        self.ir.each_ref().map(|x| {
            let mut out = vec![0.0; n];
            for (i, o) in out.iter_mut().enumerate().take(long) {
                let at = i as f64 / k;
                let from = (at - wide).ceil().max(0.0) as usize;
                let to = ((at + wide) as usize + 1).min(x.len());
                *o = (from..to.max(from)).map(|j| { let t = at - j as f64; f64::from(x[j]) * cut * sinc(cut * t) * (0.5 + 0.5 * (PI * t / wide).cos()) }).sum::<f64>() / k;
            }
            out
        })
    }

    /// 只有頭和耳朵的響應：拆成大小與兩耳的時間差再重組。量測喇叭發不出的低音（有的檔案連相位都不對，左右相加會消失）
    /// 換成兩耳一樣大；重組後的響應一開始就有聲音，連播時兩首之間不會多出空白。
    fn head(&self, rate: u32) -> [Vec<f64>; 4] {
        let old = size(self.rate).max(self.ir[0].len().next_power_of_two());
        let raw = self.ir.each_ref().map(|x| { let mut v: Vec<f64> = x.iter().map(|v| f64::from(*v)).collect(); v.resize(old, 0.0); fft(&v) });
        let hz = f64::from(self.rate) / old as f64;
        let mag = raw.each_ref().map(|x| smooth(&x[..=old / 2].iter().map(|c| c.norm()).collect::<Vec<_>>(), 1.0 / 12.0).iter().map(|p| p.max(1e-20).ln() / 2.0).collect::<Vec<_>>());
        let (a, b) = (bin(500.0, old, self.rate), bin(1500.0, old, self.rate));
        let base = mag.iter().map(|m| m[a..b].iter().sum::<f64>()).sum::<f64>() / (4 * (b - a)) as f64;
        // 250 Hz 以下全部重建，到 500 Hz 漸漸換回量到的
        let real = |f: f64| (f.max(1.0) / 250.0).log2().clamp(0.0, 1.0);
        let top = 20000.0f64.min(f64::from(self.rate) * 0.45);
        let level = |m: &[f64], f: f64| {
            let (at, w) = (f.min(top) / hz, real(f));
            let i = at as usize;
            ((m[i] + (m[i + 1] - m[i]) * at.fract()) * w + base * (1.0 - w)).exp()
        };
        // 延遲：和同樣大小、沒有延遲的響應比，最像的位置
        let late = four(|i| {
            let plain = fft(&least(&(0..=old / 2).map(|k| level(&mag[i], k as f64 * hz)).collect::<Vec<_>>()));
            let mut x = vec![C(0.0, 0.0); old * 8];
            for k in bin(500.0, old, self.rate)..bin(8000.0f64.min(top), old, self.rate) {
                x[k] = raw[i][k].mul(C(plain[k].0, -plain[k].1));
                x[old * 8 - k] = C(x[k].0, -x[k].1);
            }
            let x = back(x);
            (0..old * 4).max_by(|a, b| x[*a].total_cmp(&x[*b])).unwrap_or(0) as f64 / 8.0 / f64::from(self.rate)
        });
        let n = size(rate);
        let step = f64::from(rate) / n as f64;
        four(|i| {
            // 每顆喇叭先到的那一耳當作 0，另一耳晚多少照實。頭的大小不會讓它超過 1 毫秒
            let wait = (late[i] - late[i / 2 * 2].min(late[i / 2 * 2 + 1])).min(0.001);
            let mut x = fft(&least(&(0..=n / 2).map(|k| level(&mag[i], k as f64 * step)).collect::<Vec<_>>()));
            for k in 1..n / 2 {
                let (s, c) = (-2.0 * PI * k as f64 * step * wait).sin_cos();
                x[k] = x[k].mul(C(c, s));
                x[n - k] = C(x[k].0, -x[k].1);
            }
            x[n / 2] = C(0.0, 0.0);
            back(x)
        })
    }
}

/// 播放要用哪一個取樣率算：能照歌曲的就照歌曲的，太低的和等化器一樣升到 44.1 或 48 kHz。
pub fn rate(song: i64) -> u32 {
    RATES.into_iter().find(|r| i64::from(*r) == song).unwrap_or(match song {
        384_001.. if song % 44100 == 0 => 352_800,
        384_001.. => 384_000,
        1.. if song % 8000 == 0 => 48000,
        _ => 44100,
    })
}

/// 套用響應的那一段。前面要先固定取樣率與雙聲道。
pub fn stage(file: &Path) -> String {
    // 兩層：濾鏡的參數，再來是整條濾鏡
    let quote = |s: &str, set: &str| s.chars().flat_map(|c| set.contains(c).then_some('\\').into_iter().chain([c])).collect::<String>();
    let file = quote(&quote(&file.to_string_lossy().replace('\\', if cfg!(windows) { "/" } else { "\\" }), "\\':"), "\\'[],;");
    format!("pan=4.0|c0=c0|c1=c0|c2=c1|c3=c1[in4];amovie={file}[ir];[in4][ir]afir=irnorm=-1:precision=double:irfmt=input,pan=stereo|c0=c0+c2|c1=c1+c3,alimiter=limit=1:level=0:attack=2:release=60:latency=1")
}

/// 寫成 `afir` 讀的檔案。
pub fn write(b: &Built, rate: u32, to: &Path) -> std::io::Result<()> {
    let x: Vec<f32> = (0..b.ir[0].len()).flat_map(|i| b.ir.each_ref().map(|c| c[i] as f32)).collect();
    let part = to.with_extension("new");
    std::fs::write(&part, wav(&x, 4, rate))?;
    std::fs::rename(part, to)
}

fn wav(x: &[f32], channels: u16, rate: u32) -> Vec<u8> {
    let n = x.len() as u32 * 4;
    let mut b = Vec::with_capacity(44 + n as usize);
    b.extend(b"RIFF");
    b.extend((36 + n).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend([3, channels].iter().flat_map(|v| v.to_le_bytes()));
    b.extend([rate, rate * 4 * u32::from(channels)].iter().flat_map(|v| v.to_le_bytes()));
    b.extend([4 * channels, 32].iter().flat_map(|v| v.to_le_bytes()));
    b.extend(b"data");
    b.extend(n.to_le_bytes());
    b.extend(x.iter().flat_map(|v| v.to_le_bytes()));
    b
}

/// mpv 寫出來的雙聲道浮點檔：取樣率與內容。
fn unwav(b: &[u8]) -> Option<(u32, Vec<[f32; 2]>)> {
    let n = |at: usize, len: usize| Some(b.get(at..at + len)?.iter().rev().fold(0usize, |a, x| a << 8 | *x as usize));
    let (mut at, mut rate) = (12, 0);
    loop {
        let (id, len) = (b.get(at..at + 4)?, n(at + 4, 4)?);
        if id == b"fmt " {
            if n(at + 10, 2)? != 2 || n(at + 22, 2)? != 32 {
                return None;
            }
            rate = n(at + 12, 4)? as u32;
        } else if id == b"data" {
            let x = b[at + 8..].as_chunks::<8>().0.iter().map(|c| [f32::from_le_bytes([c[0], c[1], c[2], c[3]]), f32::from_le_bytes([c[4], c[5], c[6], c[7]])]).collect();
            return (rate > 0).then_some((rate, x));
        }
        at = at.checked_add(8 + len)?;
    }
}

/// 用 mpv 讀 SOFA 檔：左右聲道各給一個脈衝，錄下兩耳聽到的。會等，不可在伺服器的執行緒上呼叫。
pub fn read(mpv: &Path, dir: &Path, name: &str, data: &[u8]) -> R<Sofa> {
    if !data.starts_with(b"\x89HDF\r\n\x1a\n") {
        return Err("這不是 SOFA 檔".into());
    }
    let work = dir.join(format!("in-{:016x}", fastrand::u64(..)));
    std::fs::create_dir_all(&work).map_err(|e| crate::trouble::folder(dir, &e))?;
    let r = (|| {
        std::fs::write(work.join("in.sofa"), data).map_err(|e| crate::trouble::folder(dir, &e))?;
        // 檔案的取樣率要用它開一次才知道；取樣率相同時脈衝才不會先被轉換
        let (rate, x) = listen(mpv, &work, 48000)?;
        let (rate, x) = if rate == 48000 { (rate, x) } else { listen(mpv, &work, rate)? };
        let gap = (GAP * f64::from(rate)) as usize;
        let mut ir = [(0, 0), (0, 1), (1, 0), (1, 1)].map(|(c, e)| x.iter().skip(c * gap).take(gap).map(|v| v[e]).collect::<Vec<f32>>());
        clip(&mut ir);
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_millis() as i64);
        let name: String = name.trim().chars().take(60).collect();
        Sofa::checked(id, if name.is_empty() { "SOFA" } else { &name }, rate, ir).map(|s| Sofa { db: s.build(rate).db, ..s }).ok_or_else(|| BAD.to_string())
    })();
    let _ = std::fs::remove_dir_all(&work);
    r
}

fn listen(mpv: &Path, work: &Path, rate: u32) -> R<(u32, Vec<[f32; 2]>)> {
    let gap = (GAP * f64::from(rate)) as usize;
    let mut x = vec![0f32; gap * 4];
    (x[0], x[gap * 2 + 1]) = (1.0, 1.0);
    let put = |e: std::io::Error| crate::trouble::folder(work, &e);
    std::fs::write(work.join("in.wav"), wav(&x, 2, rate)).map_err(put)?;
    let _ = std::fs::remove_file(work.join("out.wav"));
    // 檔名都用相對的：讀 SOFA 檔的程式庫在 Windows 上打不開含中文的路徑
    let args: Vec<String> = ["--no-config", "--no-video", "--no-terminal", "--load-scripts=no", "--ytdl=no", "--audio-display=no", "--cover-art-auto=no", "--sub-auto=no", "--audio-format=float", "--ao=pcm",
        "--ao-pcm-file=out.wav", "--af=lavfi=[sofalizer=sofa=in.sofa]"].iter().chain(&SAFE_OPEN).chain(&["--", "in.wav"]).map(|s| s.to_string()).collect();
    let mut p = Mpv::within(mpv, &args, work).map_err(|e| format!("無法啟動 mpv：{e}"))?;
    let end = Instant::now() + WAIT;
    while !p.ended() {
        if Instant::now() > end {
            return Err(BAD.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // 濾鏡開不了時 mpv 不會寫出檔案，或是照原樣播完
    let (got, y) = std::fs::read(work.join("out.wav")).ok().and_then(|b| unwav(&b)).ok_or_else(|| why(mpv))?;
    let same = y.iter().zip(x.as_chunks().0).all(|(a, b)| a == b);
    if same || !(8000..=384_000).contains(&got) { Err(why(mpv).into()) } else { Ok((got, y)) }
}

/// 檔案不能用，還是這個 mpv 沒有讀它的功能。Windows 附的有。
fn why(mpv: &Path) -> &'static str {
    let mut text = String::new();
    let has = Mpv::pipe(mpv, &["--no-config".into(), "--af=help".into()]).is_ok_and(|(_p, mut out)| out.read_to_string(&mut text).is_ok() && text.contains("sofalizer"));
    if has { BAD } else { "這個版本的 mpv 不能讀 SOFA 檔" }
}

/// 拿掉後面聽不到的部分。
fn clip(ir: &mut [Vec<f32>; 4]) {
    let most = ir.iter().flatten().fold(0f32, |a, v| a.max(v.abs()));
    let long = ir.iter().filter_map(|x| x.iter().rposition(|v| v.abs() > most * 1e-5)).max().map_or(0, |i| i + 1);
    ir.iter_mut().for_each(|x| x.truncate(long));
}

fn trim(ir: &mut [Vec<f64>; 4]) {
    // 後半是循環運算繞回來的，不算
    let half = ir[0].len() * 3 / 4;
    let most = ir.iter().flatten().fold(0f64, |a, v| a.max(v.abs()));
    let long = ir.iter().filter_map(|x| x[..half].iter().rposition(|v| v.abs() > most * 1e-5)).max().map_or(1, |i| i + 1);
    ir.iter_mut().for_each(|x| x.truncate(long));
}

// ---------- 目前有的檔案 ----------

pub fn load(v: &Value) -> Vec<Sofa> {
    v.as_array().into_iter().flatten().filter_map(Sofa::parse).take(MOST).collect()
}

/// 算好的響應放在哪裡。沒有就現在算，算一次約十分之一秒。
pub fn file(s: &Sofa, dir: &Path, rate: u32) -> std::io::Result<PathBuf> {
    let to = dir.join(format!("{}-{rate}.wav", s.id));
    if !to.is_file() {
        std::fs::create_dir_all(dir)?;
        write(&s.build(rate), rate, &to)?;
    }
    Ok(to)
}

// ---------- 運算 ----------

#[derive(Clone, Copy, Debug)]
struct C(f64, f64);

impl C {
    fn mul(self, o: Self) -> Self {
        Self(self.0 * o.0 - self.1 * o.1, self.0 * o.1 + self.1 * o.0)
    }
    fn norm(self) -> f64 {
        self.0 * self.0 + self.1 * self.1
    }
}

/// 四段一起算。
fn four<T: Send + Default>(f: impl Fn(usize) -> T + Sync) -> [T; 4] {
    let mut all: [T; 4] = Default::default();
    all.par_iter_mut().enumerate().for_each(|(i, v)| *v = f(i));
    all
}

/// 約 0.4 秒，頻率的間隔約 2.7 Hz。
fn size(rate: u32) -> usize {
    (rate as usize * 3 / 10).next_power_of_two()
}

fn bin(f: f64, n: usize, rate: u32) -> usize {
    ((f * n as f64 / f64::from(rate)) as usize).min(n / 2)
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 { 1.0 } else { (PI * x).sin() / (PI * x) }
}

fn fft(x: &[f64]) -> Vec<C> {
    turn(x.iter().map(|v| C(*v, 0.0)).collect(), -1.0)
}

fn back(x: Vec<C>) -> Vec<f64> {
    let n = x.len() as f64;
    turn(x, 1.0).into_iter().map(|c| c.0 / n).collect()
}

/// 長度是二的次方。
fn turn(mut x: Vec<C>, sign: f64) -> Vec<C> {
    let n = x.len();
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - bits);
        if i < j {
            x.swap(i, j);
        }
    }
    let w: Vec<C> = (0..n / 2).map(|k| { let (s, c) = (sign * 2.0 * PI * k as f64 / n as f64).sin_cos(); C(c, s) }).collect();
    let mut half = 1;
    while half < n {
        for part in x.chunks_mut(half * 2) {
            let (a, b) = part.split_at_mut(half);
            for (k, (a, b)) in a.iter_mut().zip(b).enumerate() {
                let t = b.mul(w[k * (n / half / 2)]);
                (*a, *b) = (C(a.0 + t.0, a.1 + t.1), C(a.0 - t.0, a.1 - t.1));
            }
        }
        half *= 2;
    }
    x
}

/// 只給各頻率的大小（0 到一半的取樣率），做出最早把能量送出來的響應。
fn least(mag: &[f64]) -> Vec<f64> {
    let n = (mag.len() - 1) * 2;
    let logs: Vec<C> = (0..n).map(|k| C(mag[k.min(n - k)].max(1e-10).ln(), 0.0)).collect();
    let mut c = back(logs);
    c[1..n / 2].iter_mut().for_each(|v| *v *= 2.0);
    c[n / 2 + 1..].fill(0.0);
    let x = fft(&c).into_iter().map(|v| { let (s, k) = v.1.sin_cos(); let e = v.0.exp(); C(e * k, e * s) }).collect();
    back(x)
}

/// 每個頻率與上下各半個 `wide` 八度內的平均。
fn smooth(p: &[f64], wide: f64) -> Vec<f64> {
    let mut sum = vec![0.0];
    p.iter().for_each(|v| sum.push(sum[sum.len() - 1] + v));
    let k = 2f64.powf(wide / 2.0);
    (0..p.len()).map(|i| {
        let (a, b) = ((i as f64 / k) as usize, ((i as f64 * k).ceil() as usize + 1).min(p.len()));
        (sum[b] - sum[a]) / (b - a) as f64
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 假的耳朵：正面偏左右各 30 度，兩耳差 0.25 毫秒與 6 dB。`low` 是假的、沒有低音的量測喇叭。
    fn fake(rate: u32, low: bool) -> Sofa {
        let put = |late: f64, gain: f64| {
            let mut x = vec![0f64; 512];
            for (i, v) in x.iter_mut().enumerate() {
                let t = i as f64 - (0.001 + late) * f64::from(rate);
                *v = gain * sinc(t) * if t.abs() < 40.0 { 0.5 + 0.5 * (PI * t / 40.0).cos() } else { 0.0 };
            }
            if low {
                let (mut a, mut b) = (0.0, 0.0);
                let k = (-2.0 * PI * 400.0 / f64::from(rate)).exp();
                for v in &mut x {
                    let y = k * (b + *v - a);
                    (a, b) = (*v, y);
                    *v = y;
                }
            }
            x.into_iter().map(|v| v as f32).collect::<Vec<_>>()
        };
        Sofa::checked(5, "假耳朵", rate, [put(0.0, 1.0), put(0.00025, 0.5), put(0.00025, 0.5), put(0.0, 1.0)]).unwrap()
    }

    fn gain(x: &[f64], f: f64, rate: u32) -> (f64, f64) {
        let w = 2.0 * PI * f / f64::from(rate);
        let c = x.iter().enumerate().fold(C(0.0, 0.0), |a, (i, v)| C(a.0 + v * (w * i as f64).cos(), a.1 - v * (w * i as f64).sin()));
        (10.0 * c.norm().log10(), c.1.atan2(c.0))
    }

    #[test]
    fn keeps_direction_and_evens_out_the_tone() {
        for (from, low) in [(44100, false), (48000, true)] {
            let s = fake(from, low);
            assert!(!s.room());
            for to in [44100, 48000, 96000, 384_000] {
                let b = s.build(to);
                let two = |f: f64| (gain(&b.ir[0], f, to), gain(&b.ir[1], f, to));
                // 低音兩耳一樣大，不會消失
                let ((near, _), (far, _)) = two(80.0);
                assert!((near - far).abs() < 0.5, "{from} {to} {near} {far}");
                // 高一點就有差別，而且另一耳晚 0.25 毫秒
                let ((near, a), (far, z)) = two(1500.0);
                assert!((near - far - 6.0).abs() < 0.6, "{from} {to} {near} {far}");
                let late = (a - z).rem_euclid(2.0 * PI) / (2.0 * PI * 1500.0);
                assert!((late - 0.00025).abs() < 0.00002, "{from} {to} {late}");
                // 平均下來各頻率一樣大聲
                let loud = |f: f64| { let (l, r) = (gain(&b.ir[0], f, to).0, gain(&b.ir[1], f, to).0); 10.0 * (10f64.powf(l / 10.0) + 10f64.powf(r / 10.0)).log10() };
                let (bass, mid) = ([60.0, 90.0, 120.0].map(loud).iter().sum::<f64>() / 3.0, [900.0, 2100.0, 5000.0].map(loud).iter().sum::<f64>() / 3.0);
                assert!((bass - mid).abs() < 3.0, "{from} {to} {bass} {mid}");
                // 不破音；第一個取樣就有聲音
                let most = (1..400).map(|i| f64::from(i) * 50.0).flat_map(|f| [0, 1].map(|e| 10f64.powf(gain(&b.ir[e], f, to).0 / 20.0) + 10f64.powf(gain(&b.ir[e + 2], f, to).0 / 20.0))).fold(0.0, f64::max);
                assert!(most < 1.0 && most > 0.9, "{from} {to} {most}");
                assert!((-10.0..-2.0).contains(&b.db), "{}", b.db);
                assert!(b.ir[0][0].abs() > b.ir[0].iter().fold(0.0, |a, v| f64::max(a, v.abs())) * 0.3, "{from} {to}");
            }
        }
    }

    #[test]
    fn rooms_keep_their_echo() {
        let mut s = fake(48000, false);
        s.ir.iter_mut().for_each(|x| { x.resize(9000, 0.0); x[8000] = 0.3 });
        assert!(s.room());
        for to in [44100, 96000] {
            let b = s.build(to);
            let near = 8000 * to as usize / 48000;
            let late = b.ir[0][near - 50..near + 50].iter().fold(0.0, |a, v| f64::max(a, v.abs()));
            let first = b.ir[0][..500].iter().fold(0.0, |a, v| f64::max(a, v.abs()));
            assert!((late / first - 0.3).abs() < 0.06, "{to} {}", late / first);
        }
    }

    #[test]
    fn saved_and_bad_data() {
        let s = Sofa { db: -7.0, ..fake(44100, false) };
        assert_eq!(load(&json!([s.json(), {"id": 1}, null, {"id": 2, "name": "x", "rate": 44100, "db": 0, "ir": "AAAA"}])), vec![s]);
        assert!(load(&json!({"x": 1})).is_empty());
        let mut x = [vec![1f32], vec![1.0], vec![1.0], vec![f32::NAN]];
        assert_eq!(Sofa::checked(1, "", 48000, x.clone()), None);
        x[3][0] = 0.0;
        assert_eq!(Sofa::checked(1, "", 48000, x), None, "少一耳");
        assert_eq!([44100, 22050, 16000, 96000, 768_000, 705_600, 50000, 0].map(rate), [44100, 44100, 48000, 96000, 384_000, 352_800, 44100, 44100]);
        assert!(read(Path::new("沒有"), Path::new("/"), "x", b"RIFF").unwrap_err().contains("不是 SOFA"));
    }
}
