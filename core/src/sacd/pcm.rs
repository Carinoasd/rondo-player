//! DSD64 換成 352.8 kHz 的 32 位元浮點 PCM，每個位元組（8 個取樣）換成一個取樣。
//!
//! 112 階的線性相位低通（Kaiser 窗），和取樣率每 8 個取一個合在一起算。位元是 1 當 +1、0 當 -1，直流增益是 1，
//! 和 FFmpeg 解 DSF 一樣大聲。40 kHz 以內平坦（差 0.004 dB 以內），超過 264.6 kHz、會折回 88.2 kHz 以內的衰減 140 dB。
//!
//! 時間的約定：第 n 個取樣是第 n 個位元組開頭的那一刻（n / 352800 秒）。FFmpeg 的濾波器沒有補掉延遲，
//! 同樣的聲音剛好晚 5 個取樣（14 微秒）；要和它完全一樣，從早 5 個位元組的地方開始給就好。
use std::f64::consts::PI;
use std::sync::LazyLock;

/// 每個聲道在前後各要多給幾個位元組：濾波器左右對稱，輸出和輸入的時間對齊，不延遲。
pub const EDGE: usize = 7;

const BYTES: usize = EDGE * 2;
const TAPS: usize = BYTES * 8;
/// 衰減 6 dB 的頻率。
const CUT: f64 = 135_000.0 / 2_822_400.0;
const BETA: f64 = 15.0;

/// 第 k 個歷史位元組是 b 時的那一份，早播的在前。64 位元相加，誤差遠小於輸出的 32 位元。
static TABLE: LazyLock<Vec<[f64; 256]>> = LazyLock::new(|| {
    let one = |c: &[f64], b: usize| (0..8).map(|i| if b & (0x80 >> i) != 0 { c[i] } else { -c[i] }).sum();
    taps().as_chunks::<8>().0.iter().map(|c| std::array::from_fn(|b| one(c, b))).collect()
});

/// 零階修正 Bessel 函數。
fn bessel(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
    while term > sum * 1e-17 {
        term *= (x / 2.0 / k).powi(2);
        sum += term;
        k += 1.0;
    }
    sum
}

/// 濾波器的係數。八個相位各自調成總和 1/8，352.8 kHz 的倍數就完全濾掉，靜音的樣式不會變成直流。
fn taps() -> Vec<f64> {
    let mut h: Vec<f64> = (0..TAPS)
        .map(|i| {
            let t = i as f64 - (TAPS as f64 - 1.0) / 2.0;
            let x = 2.0 * t / TAPS as f64;
            (2.0 * PI * CUT * t).sin() / t * bessel(BETA * (1.0 - x * x).sqrt())
        })
        .collect();
    for p in 0..8 {
        let sum: f64 = h.iter().skip(p).step_by(8).sum();
        h.iter_mut().skip(p).step_by(8).for_each(|v| *v /= sum * 8.0);
    }
    h
}

/// `src` 是雙聲道輪流一個位元組，先播的位元在高位，長度是 `(out.len() / 2 + EDGE * 2) * 2`；
/// `out` 是雙聲道輪流一個取樣。同一個位置不論從哪裡開始算，結果都一樣。
///
/// 全 1 是 1.0、全 0 是 -1.0；刻意拼出來的位元最多到 ±1.33，不會更大，也不在這裡截掉。
pub fn convert(src: &[u8], out: &mut [f32]) {
    assert_eq!(src.len(), out.len() + EDGE * 4, "前後要各多給 EDGE 個位元組");
    let table: &[[f64; 256]; BYTES] = TABLE.as_slice().try_into().expect("表的大小固定");
    for (o, w) in out.iter_mut().zip(src.windows(BYTES * 2 - 1)) {
        let mut sum = 0.0;
        for (t, b) in table.iter().zip(w.iter().step_by(2)) {
            sum += t[usize::from(*b)];
        }
        *o = sum as f32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 頻率 f 的增益（dB）。
    fn gain(h: &[f64], f: f64) -> f64 {
        let mid = (TAPS as f64 - 1.0) / 2.0;
        let sum: f64 = h.iter().enumerate().map(|(i, c)| c * (2.0 * PI * f / 2_822_400.0 * (i as f64 - mid)).cos()).sum();
        20.0 * sum.abs().max(1e-12).log10()
    }

    fn worst(h: &[f64], from: u32, to: u32) -> f64 {
        (from..=to).step_by(200).map(|f| gain(h, f.into())).fold(f64::MIN, f64::max)
    }

    #[test]
    fn response() {
        let h = taps();
        for f in (0..=20_000).step_by(200) {
            assert!(gain(&h, f.into()).abs() < 0.0001, "{f}");
        }
        for f in (20_000..=40_000).step_by(200) {
            assert!(gain(&h, f.into()).abs() < 0.004, "{f}");
        }
        // 88.2 kHz 以內不比 FFmpeg 多衰減，也幾乎不多留超音波雜訊
        assert!((-0.60..-0.55).contains(&gain(&h, 88_200.0)));
        assert!(worst(&h, 264_600, 1_411_200) < -140.0);
        for k in 1..=4 {
            assert!(worst(&h, k * 352_800 - 40_000, (k * 352_800 + 40_000).min(1_411_200)) < -144.0);
        }
    }

    #[test]
    fn symmetric_and_bounded() {
        let h = taps();
        assert!((0..TAPS).all(|i| (h[i] - h[TAPS - 1 - i]).abs() < 1e-15));
        let peak: f64 = h.iter().map(|c| c.abs()).sum();
        assert!((h.iter().sum::<f64>() - 1.0).abs() < 1e-12);
        assert!((1.32..1.33).contains(&peak), "{peak}");
        // 最壞的樣式：每一位都和係數同號
        let src: Vec<u8> = h.chunks(8).flat_map(|c| [c.iter().fold(0, |b, v| b << 1 | u8::from(*v > 0.0)); 2]).collect();
        let mut out = [0.0; 2];
        convert(&[&src[..], &[0; 2]].concat(), &mut out);
        assert_eq!(out, [peak as f32; 2]);
    }
}
