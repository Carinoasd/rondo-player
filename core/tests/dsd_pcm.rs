//! DSD64 換成 PCM：用自己做的 1 位元訊號量音量、時間、失真，並和 FFmpeg 解出來的比。
use rondo_core::sacd::pcm::{convert, EDGE};
use std::f64::consts::PI;
use std::process::Command;

const RATE: f64 = 352_800.0;
/// 量測的長度，1/40 秒：頻率每格 40 Hz，1 kHz 剛好在格子上。
const SPAN: usize = 8820;
const SKIP: usize = 2000;

/// 雙聲道的一段換成 PCM，前後補靜音。
fn pcm(data: &[u8]) -> Vec<f32> {
    let edge = [0x69; EDGE * 2];
    let mut out = vec![0.0; data.len()];
    convert(&[&edge, data, &edge].concat(), &mut out);
    out
}

/// 五階 sigma-delta 調變器（噪訊是 Butterworth 高通的形狀，高頻增益 1.5），訊號本身不延遲、不變大小。
fn modulate(bytes: usize, f: f64, amp: f64) -> Vec<u8> {
    const N: [f64; 5] = [-5.0, 10.0, -10.0, 5.0, -1.0];
    const D: [f64; 5] = [-4.192282, 7.085791, -6.029607, 2.581208, -0.444444];
    let (mut e, mut w) = ([0.0; 5], [0.0; 5]);
    let mut bit = |i: usize| {
        let x: f64 = (0..5).map(|k| (N[k] - D[k]) * e[k] - D[k] * w[k]).sum();
        let v = amp * (2.0 * PI * f * (i as f64 + 0.5) / RATE / 8.0).sin() + x;
        e.rotate_right(1);
        w.rotate_right(1);
        (e[0], w[0]) = (if v >= 0.0 { 1.0 } else { -1.0 } - v, x);
        u8::from(v >= 0.0)
    };
    (0..bytes).map(|n| (0..8).fold(0, |b, k| b << 1 | bit(n * 8 + k))).collect()
}

fn stereo(l: &[u8], r: &[u8]) -> Vec<u8> {
    l.iter().zip(r).flat_map(|(a, b)| [*a, *b]).collect()
}

/// 某個頻率的振幅與相位（以 sin 為準），加 Hann 窗；取樣 i 的時間是 (i + shift) / rate。
fn tone(x: &[f64], rate: f64, shift: f64, f: f64) -> (f64, f64) {
    let (mut s, mut c) = (0.0, 0.0);
    for (i, v) in x.iter().enumerate() {
        let t = i as f64 + shift;
        let v = v * (1.0 - (2.0 * PI * t / x.len() as f64).cos());
        let (a, b) = (2.0 * PI * f * t / rate).sin_cos();
        s += v * a;
        c += v * b;
    }
    let n = x.len() as f64 / 2.0;
    ((s / n).hypot(c / n), c.atan2(s))
}

/// 1 kHz 以外、20 kHz 以內剩下的（dBFS）。
fn rest(x: &[f64], rate: f64, shift: f64) -> f64 {
    let bins = (1..=500).filter(|k| !(23..=27).contains(k));
    10.0 * bins.map(|k| tone(x, rate, shift, k as f64 * 40.0).0.powi(2)).sum::<f64>().log10()
}

fn left(x: &[f32], from: usize) -> Vec<f64> {
    x.iter().step_by(2).skip(from).take(SPAN).map(|v| f64::from(*v)).collect()
}

#[test]
fn silence_is_silent() {
    for b in [0x69, 0x96, 0x55, 0xAA, 0x33, 0xCC, 0x0F] {
        let out = pcm(&[b; 2000]);
        assert!(out[EDGE * 4..2000 - EDGE * 4].iter().all(|v| v.abs() < 1e-12), "{b:02X}");
    }
}

#[test]
fn full_scale_does_not_overflow() {
    for (b, v) in [(0xFF, 1.0), (0x00, -1.0)] {
        let out = pcm(&[b; 2000]);
        assert!(out[EDGE * 4..2000 - EDGE * 4].iter().all(|x| *x == v));
        assert!(out.iter().all(|x| x.abs() < 1.33));
    }
}

#[test]
fn channels_and_blocks_do_not_matter() {
    let mut rng = fastrand::Rng::with_seed(1);
    let src: Vec<u8> = (0..6000 + EDGE * 4).map(|_| rng.u8(..)).collect();
    let mut whole = vec![0.0; 6000];
    convert(&src, &mut whole);
    for frames in [1, 7, 588, 1000] {
        let mut parts = vec![0.0; 6000];
        for (i, out) in parts.chunks_mut(frames * 2).enumerate() {
            let at = i * frames * 2;
            convert(&src[at..at + out.len() + EDGE * 4], out);
        }
        assert!(whole.iter().zip(&parts).all(|(a, b)| a.to_bits() == b.to_bits()), "{frames}");
    }
    let swapped: Vec<u8> = src.chunks(2).flat_map(|c| [c[1], c[0]]).collect();
    let mut other = vec![0.0; 6000];
    convert(&swapped, &mut other);
    assert!(whole.chunks(2).zip(other.chunks(2)).all(|(a, b)| a[0] == b[1] && a[1] == b[0]));
    convert(&[0; EDGE * 4], &mut []);
}

#[test]
fn sine_keeps_level_time_and_quality() {
    let dsd = modulate(SPAN + SKIP * 2, 1000.0, 0.5);
    let out = left(&pcm(&stereo(&dsd, &dsd)), SKIP);
    let (amp, phase) = tone(&out, RATE, 0.0, 1000.0);
    // 量測從第 SKIP 個取樣開始，相位要扣掉；晚一個取樣是 0.0178
    let want = 2.0 * PI * 1000.0 * SKIP as f64 / RATE;
    let off = (phase - want + PI).rem_euclid(2.0 * PI) - PI;
    assert!((20.0 * (amp / 0.5).log10()).abs() < 0.0005, "{amp}");
    assert!(off.abs() < 0.0178 * 0.01, "{off}");

    // 直接從位元量的底
    let bits: Vec<f64> = dsd[SKIP..SKIP + SPAN]
        .iter()
        .flat_map(|b| (0..8).map(move |k| if b & (0x80 >> k) != 0 { 1.0 } else { -1.0 }))
        .collect();
    let (floor, got) = (rest(&bits, RATE * 8.0, 0.5), rest(&out, RATE, 0.0));
    println!("調變器 {floor:.2} dBFS，轉換後 {got:.2} dBFS");
    assert!(floor < -95.0 && got < floor + 0.1, "{floor} {got}");
}

/// 雙聲道 DSD64 的 DFF 檔。
fn dff(data: &[u8]) -> Vec<u8> {
    let chunk = |id: &[u8], b: &[u8]| [id, &(b.len() as u64).to_be_bytes(), b, &[0][..b.len() % 2]].concat();
    let prop = [
        b"SND ".to_vec(),
        chunk(b"FS  ", &2_822_400u32.to_be_bytes()),
        chunk(b"CHNL", b"\0\x02SLFTSRGT"),
        chunk(b"CMPR", b"DSD \x0enot compressed\0"),
    ];
    let ver = chunk(b"FVER", &0x0105_0000u32.to_be_bytes());
    chunk(b"FRM8", &[b"DSD ".to_vec(), ver, chunk(b"PROP", &prop.concat()), chunk(b"DSD ", data)].concat())
}

#[test]
fn same_level_as_ffmpeg() {
    let runs = |p: &&str| Command::new(p).arg("-version").output().is_ok_and(|o| o.status.success());
    let Some(ffmpeg) = ["ffmpeg", "/opt/mm/envs/mpv/bin/ffmpeg"].into_iter().find(runs) else {
        eprintln!("沒有 ffmpeg，略過");
        return;
    };
    let mono = modulate(SPAN + SKIP * 2, 1000.0, 0.5);
    let dsd = stereo(&mono, &mono);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.dff");
    std::fs::write(&path, dff(&dsd)).unwrap();
    let run = Command::new(ffmpeg).args(["-v", "error", "-i"]).arg(&path).args(["-f", "f32le", "-"]).output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let theirs: Vec<f32> = run.stdout.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
    assert_eq!(theirs.len(), dsd.len());

    let (a, p) = tone(&left(&pcm(&dsd), SKIP), RATE, 0.0, 1000.0);
    let (b, q) = tone(&left(&theirs, SKIP), RATE, 0.0, 1000.0);
    let late = (p - q).rem_euclid(2.0 * PI) / (2.0 * PI * 1000.0) * RATE;
    println!("音量差 {:.6} dB，FFmpeg 晚 {late:.4} 個取樣", 20.0 * (a / b).log10());
    assert!((20.0 * (a / b).log10()).abs() < 0.01);
    assert!((late - 5.0).abs() < 0.01, "{late}");
}

/// 量速度用，沒有最佳化的不算數：`cargo test --release --test dsd_pcm -- --ignored --nocapture`。
#[test]
#[ignore = "只量速度"]
fn speed() {
    let src = vec![0x5A; 705_600 * 10];
    let start = std::time::Instant::now();
    std::hint::black_box(pcm(&src));
    let times = 10.0 / start.elapsed().as_secs_f64();
    println!("即時的 {times:.0} 倍");
    assert!(cfg!(debug_assertions) || times > 100.0);
}
