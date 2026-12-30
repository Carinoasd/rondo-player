#![allow(dead_code)]
//! 測試共用：認得出位置的雜訊，以及把小小的 TAK 接成很長的整軌。
use base64::Engine;

/// 不會重複的雜訊，從哪裡開始聽都認得出位置。
pub fn noise(n: usize) -> impl Iterator<Item = i64> {
    let mut x = 1u32;
    (0..n).map(move |_| {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345) & 0x7fff_ffff;
        i64::from(x >> 16)
    })
}

pub fn stored(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(text.split_whitespace().collect::<String>()).unwrap()
}

fn crc24(b: &[u8]) -> [u8; 3] {
    let c = b.iter().fold(0xb7_04ceu32, |c, x| (0..8).fold(c ^ u32::from(*x) << 16, |c, _| (c << 1 ^ if c & 0x80_0000 != 0 { 0x86_4cfb } else { 0 }) & 0xff_ffff));
    c.to_le_bytes()[..3].try_into().unwrap()
}

/// 第 `i` 格放的是小樣本的哪一格。順序不重複，錯一格就聽得出來。
fn pick(i: usize) -> usize {
    1 + i.wrapping_mul(2_654_435_761) % 1_000_003 % 21
}

/// 把小樣本的格子打散、重新編號，接成很長的檔案：8 kHz、單聲道，一格 2000 個取樣。回傳檔案與每一格的位置。
pub fn long(count: usize) -> (Vec<u8>, Vec<usize>) {
    let small = stored(include_str!("../fixtures/noise.tak.b64"));
    let mut at = Vec::new();
    for i in 0..small.len() - 40 {
        // 一般的格子開頭八個位元組，帶規格的十九個
        let v = u32::from_le_bytes([small[i + 2], small[i + 3], small[i + 4], 0]);
        let n = match (small[i..].starts_with(&[0xff, 0xa0]), v & 7) { (true, 0) => 5, (true, 2) => 16, _ => continue };
        if v >> 3 == at.len() as u32 && crc24(&small[i..i + n]) == small[i + n..i + n + 3] {
            at.push((i, n + 3));
        }
    }
    assert!(at.len() >= 23, "{}", at.len());
    let info = small.windows(3).position(|w| w == b"\x01\x0d\0").unwrap() + 4;
    let n = (count * 2000) as u128;
    let mut spec: [u8; 16] = [0; 16];
    spec[..10].copy_from_slice(&small[info..info + 10]);
    let spec = (u128::from_le_bytes(spec) & !(((1 << 35) - 1) << 14) | n << 14).to_le_bytes();
    let mut out = [b"tBaK\x01\x0d\0\0", &spec[..10], &crc24(&spec[..10]), &[0; 4]].concat();
    let mut places = Vec::new();
    for i in 0..count {
        let (from, skip) = at[pick(i)];
        let to = at[pick(i) + 1].0;
        let last = i + 1 == count;
        let flags = u32::from(last) | if i % 8 == 0 { 2 } else { 0 };
        let mut h = [&[0xff, 0xa0][..], &((i as u32) << 3 | flags).to_le_bytes()[..3]].concat();
        if last {
            h.extend(1999u16.to_le_bytes());
        }
        if i % 8 == 0 {
            h.extend(&spec[..10]);
            h.push(0);
        }
        let sum = crc24(&h);
        h.extend(sum);
        places.push(out.len());
        out.extend(h);
        out.extend(&small[from + skip..to]);
    }
    (out, places)
}

/// 應該聽到的：自己算的，不靠任何一種解碼。
pub fn sound(count: usize) -> Vec<i16> {
    let all: Vec<i16> = noise(48000).map(|v| (v % 7 - 3) as i16).collect();
    (0..count).flat_map(|i| all[pick(i) * 2000..][..2000].to_vec()).collect()
}
