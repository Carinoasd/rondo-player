//! 聲音相似度的小量評測：合成二十四種曲風各十首，看聲音特徵能不能把同一種曲風的歌找在一起。
//!
//! 同一種曲風的歌，調性、音量、錄音的明暗、旋律、混音比例都不同；曲風之間的速度與音色有重疊。還沒接到程式裡。
use fastrand::Rng;
use rayon::prelude::*;
use std::f32::consts::TAU;
use std::time::Instant;

const RATE: f32 = 11025.0;
const SECS: usize = 24;
const STYLES: usize = 24;
const EACH: usize = 10;
const FFT: usize = 512;
const HOP: usize = 256;
const BANDS: usize = 20;

#[derive(Clone)]
struct Style {
    bpm: f32,
    /// 泛音衰減，越小越亮
    dark: f32,
    drums: f32,
    hats: usize,
    pad: f32,
    lead: f32,
    vibrato: f32,
    /// 一拍幾個音
    notes: usize,
    attack: f32,
}

fn style(r: &mut Rng) -> Style {
    Style { bpm: 65.0 + r.f32() * 115.0, dark: 0.6 + r.f32() * 1.8, drums: if r.u8(..4) == 0 { 0.0 } else { r.f32() }, hats: [0, 2, 4][r.usize(..3)], pad: r.f32() * 0.6, lead: 0.3 + r.f32() * 0.5, vibrato: r.f32() * 0.01, notes: [1, 2, 2, 4][r.usize(..4)], attack: 0.003 + r.f32().powi(2) * 0.15 }
}

fn song(s: &Style, r: &mut Rng) -> Vec<f32> {
    let mut near = |x: f32, by: f32| x * (1.0 + by * (r.f32() * 2.0 - 1.0));
    let s = Style { bpm: near(s.bpm, 0.08), dark: near(s.dark, 0.15), drums: near(s.drums, 0.35), pad: near(s.pad, 0.4), lead: near(s.lead, 0.3), vibrato: near(s.vibrato, 0.3), attack: near(s.attack, 0.3), ..s.clone() };
    let n = RATE as usize * SECS;
    let mut out = vec![0.0f32; n];
    let beat = 60.0 / s.bpm * RATE;
    let root = 110.0 * 2f32.powf(r.f32());
    let scale = [0, 2, 4, 5, 7, 9, 11, 12, 14];
    let hz = |k: i32| root * 2f32.powf(k as f32 / 12.0);
    let tone = |out: &mut [f32], from: usize, len: usize, f: f32, vol: f32, dark: f32, attack: f32| {
        let top = ((RATE / 2.0 / f) as usize).min(10);
        let amp: Vec<f32> = (1..=top).map(|h| (h as f32).powf(-dark)).collect();
        for i in 0..len.min(n.saturating_sub(from)) {
            let t = i as f32 / RATE;
            let env = (t / attack).min(1.0) * (1.0 - i as f32 / len as f32);
            let p = TAU * f * (t + s.vibrato / 34.0 * (34.0 * t).sin());
            out[from + i] += vol * env * amp.iter().enumerate().map(|(h, a)| a * (p * (h + 1) as f32).sin()).sum::<f32>();
        }
    };
    let bars = (n as f32 / beat / 4.0) as usize + 1;
    for bar in 0..bars {
        let chord = scale[r.usize(..6)];
        let at = |b: f32| ((bar as f32 * 4.0 + b) * beat) as usize;
        for k in [0, 4, 7] {
            tone(&mut out, at(0.0), (4.0 * beat) as usize, hz(chord + k), s.pad * 0.3, s.dark + 0.4, 0.08);
        }
        for i in 0..4 * s.notes {
            if r.u8(..5) > 0 {
                tone(&mut out, at(i as f32 / s.notes as f32), (beat / s.notes as f32 * 1.1) as usize, hz(12 + scale[r.usize(..9)]), s.lead * 0.4, s.dark, s.attack);
            }
        }
        for b in 0..4 {
            let from = at(b as f32);
            for i in 0..(0.12 * RATE) as usize {
                if let Some(x) = out.get_mut(from + i) {
                    let t = i as f32 / RATE;
                    *x += s.drums * (-t * 30.0).exp() * if b % 2 == 0 { (TAU * (50.0 + 80.0 * (-t * 40.0).exp()) * t).sin() } else { (r.f32() * 2.0 - 1.0) * 0.6 };
                }
            }
            for h in 0..s.hats {
                let from = at(b as f32 + h as f32 / s.hats as f32);
                let mut last = 0.0;
                for i in 0..(0.03 * RATE) as usize {
                    if let Some(x) = out.get_mut(from + i) {
                        let v = r.f32() * 2.0 - 1.0;
                        *x += s.drums * 0.25 * (v - last) * (-(i as f32) / RATE * 120.0).exp();
                        last = v;
                    }
                }
            }
        }
    }
    // 每張唱片的音量、明暗與底噪不同
    let (gain, tilt, noise) = (0.1 + r.f32() * 0.5, r.f32() * 0.5 - 0.25, r.f32() * 0.01);
    let mut last = 0.0;
    out.iter_mut().for_each(|x| {
        let v = *x;
        *x = ((v + tilt * last) * gain).tanh() + noise * (r.f32() * 2.0 - 1.0);
        last = v;
    });
    out
}

fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        for k in 0..len / 2 {
            let (s, c) = (-TAU * k as f32 / len as f32).sin_cos();
            for i in (k..n).step_by(len) {
                let m = i + len / 2;
                let (x, y) = (re[m] * c - im[m] * s, re[m] * s + im[m] * c);
                (re[m], im[m]) = (re[i] - x, im[i] - y);
                (re[i], im[i]) = (re[i] + x, im[i] + y);
            }
        }
        len *= 2;
    }
}

/// 每一格各頻帶的能量（分貝）。
fn bands(x: &[f32]) -> Vec<[f32; BANDS]> {
    let mel = |f: f32| (1.0 + f / 700.0).ln();
    let of: Vec<usize> = (0..FFT / 2).map(|i| (mel(i as f32 * RATE / FFT as f32) / mel(RATE / 2.0) * BANDS as f32) as usize).collect();
    let win: Vec<f32> = (0..FFT).map(|i| 0.5 - 0.5 * (TAU * i as f32 / FFT as f32).cos()).collect();
    x.windows(FFT).step_by(HOP).map(|w| {
        let mut re: Vec<f32> = w.iter().zip(&win).map(|(a, b)| a * b).collect();
        let mut im = vec![0.0; FFT];
        fft(&mut re, &mut im);
        let mut b = [1e-6f32; BANDS];
        for (i, k) in of.iter().enumerate().skip(1) {
            b[*k] += re[i] * re[i] + im[i] * im[i];
        }
        b.map(|e| 10.0 * e.log10())
    }).collect()
}

fn mean(x: impl Iterator<Item = f32> + Clone) -> f32 {
    x.clone().sum::<f32>() / x.count().max(1) as f32
}

fn spread(x: impl Iterator<Item = f32> + Clone) -> f32 {
    let m = mean(x.clone());
    mean(x.map(|v| (v - m) * (v - m))).sqrt()
}

/// 速度、音色與能量。`simple` 只有音量、明暗與起音多寡。
fn features(x: &[f32]) -> [Vec<f32>; 3] {
    let b = bands(x);
    let loud = |f: &[f32; BANDS]| mean(f.iter().copied());
    let flux: Vec<f32> = b.windows(2).map(|w| w[0].iter().zip(&w[1]).map(|(a, b)| (b - a).max(0.0)).sum::<f32>() / BANDS as f32).collect();
    let center = |f: &[f32; BANDS]| { let e = f.map(|d| 10f32.powf(d / 10.0)); e.iter().enumerate().map(|(i, v)| i as f32 * v).sum::<f32>() / e.iter().sum::<f32>() };
    let simple = vec![mean(b.iter().map(loud)), mean(b.iter().map(center)), mean(flux.iter().copied())];
    // 音色：先去掉整體音量，再看各頻帶的平均與起伏
    let shape: Vec<[f32; BANDS]> = b.iter().map(|f| { let m = loud(f); f.map(|v| v - m) }).collect();
    let mut tone: Vec<f32> = (0..BANDS).map(|k| mean(shape.iter().map(|f| f[k]))).collect();
    tone.extend((0..BANDS).map(|k| spread(b.iter().map(|f| f[k]))));
    // 節奏：起音強度的自相關，換成和速度無關的對數刻度
    let m = mean(flux.iter().copied());
    let per = RATE / HOP as f32 * 60.0;
    let all: f32 = flux.iter().map(|v| (v - m) * (v - m)).sum::<f32>() + 1e-6;
    let mut beat: Vec<f32> = (0..16).map(|i| {
        let lag = per / (60.0 * 2f32.powf(i as f32 / 8.0));
        let at = |lag: usize| flux.iter().zip(&flux[lag..]).map(|(a, b)| (a - m) * (b - m)).sum::<f32>() / all;
        let (l, f) = (lag as usize, lag.fract());
        at(l) * (1.0 - f) + at(l + 1) * f
    }).collect();
    beat.push(m);
    beat.push(spread(flux.iter().copied()));
    [simple, tone, beat]
}

pub fn run(seed: u64) {
    let mut r = Rng::with_seed(seed ^ 0x50d);
    let styles: Vec<Style> = (0..STYLES).map(|_| style(&mut r)).collect();
    let jobs: Vec<(usize, u64, f32)> = (0..STYLES * EACH).map(|i| (i % STYLES, r.u64(..), 1996.0 + ((i % STYLES * 5) % 25) as f32 + r.f32() * 12.0)).collect();
    let t = Instant::now();
    let songs: Vec<Vec<f32>> = jobs.par_iter().map(|(s, k, _)| song(&styles[*s], &mut Rng::with_seed(*k))).collect();
    let made = t.elapsed();
    let t = Instant::now();
    let got: Vec<[Vec<f32>; 3]> = songs.iter().map(|x| features(x)).collect();
    println!("{} 首各 {SECS} 秒：合成 {:.1} 秒，分析一首 {:.0} ms", songs.len(), made.as_secs_f64(), t.elapsed().as_secs_f64() * 1000.0 / songs.len() as f64);
    // 每一維先除以全體的標準差
    let scaled = |k: usize| -> Vec<Vec<f32>> {
        let n = got[0][k].len();
        let by: Vec<(f32, f32)> = (0..n).map(|d| (mean(got.iter().map(|g| g[k][d])), spread(got.iter().map(|g| g[k][d])).max(1e-6))).collect();
        got.iter().map(|g| g[k].iter().zip(&by).map(|(v, (m, s))| (v - m) / s / (n as f32).sqrt()).collect()).collect()
    };
    let part = [scaled(0), scaled(1), scaled(2)];
    let far = |k: usize, a: usize, b: usize| part[k][a].iter().zip(&part[k][b]).map(|(x, y)| (x - y) * (x - y)).sum::<f32>();
    let year = |a: usize, b: usize| (jobs[a].2 - jobs[b].2).abs();
    type Far<'a> = Box<dyn Fn(usize, usize) -> f32 + 'a>;
    let ways: [(&str, Far); 6] = [("現在：只看年份", Box::new(year)), ("音量、明暗、起音", Box::new(|a, b| far(0, a, b))), ("只看音色", Box::new(|a, b| far(1, a, b))), ("只看節奏", Box::new(|a, b| far(2, a, b))),
        ("音色加節奏", Box::new(|a, b| far(1, a, b) + far(2, a, b))), ("音色加一半節奏", Box::new(|a, b| far(1, a, b) + 0.5 * far(2, a, b)))];
    println!("隨機會有 {:.1}%", 100.0 * (EACH - 1) as f64 / (jobs.len() - 1) as f64);
    for (name, far) in ways {
        let (mut one, mut five) = (0, 0);
        for a in 0..jobs.len() {
            let mut l: Vec<usize> = (0..jobs.len()).filter(|b| *b != a).collect();
            l.sort_by(|x, y| far(a, *x).total_cmp(&far(a, *y)));
            one += usize::from(jobs[l[0]].0 == jobs[a].0);
            five += l[..5].iter().filter(|b| jobs[**b].0 == jobs[a].0).count();
        }
        println!("{name}：最像的一首同曲風 {:.1}%，前五首 {:.1}%", 100.0 * one as f64 / jobs.len() as f64, 20.0 * five as f64 / jobs.len() as f64);
    }
}
