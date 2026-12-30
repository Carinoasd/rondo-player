//! DST 解壓縮：自己編的（每一種寫法）、和 FFmpeg 對照、真的樣本、壞資料。
//!
//! 樣本不放進來：FFmpeg 的公開測試檔 dst-64fs44-2ch.dff 用環境變數 `RONDO_DST_SAMPLE` 指定，沒有就跳過。
//! `RONDO_DST_ROUNDS` 可以把亂數測試的次數加倍（預設 1）。
#[path = "common/dst_encoder.rs"]
mod dst_encoder;

use dst_encoder::{encode, encode_with, sound, Coding, Cut, Plan};
use fastrand::Rng;
use rondo_core::sacd::dst::{Decoder, FRAME};
use sha1::{Digest, Sha1};
use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

fn rounds(n: usize) -> usize {
    n * std::env::var("RONDO_DST_ROUNDS").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
}

fn hash(b: &[u8]) -> String {
    Sha1::digest(b).iter().map(|b| format!("{b:02x}")).collect()
}

fn decode(channels: usize, frame: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = vec![0; FRAME * channels];
    Decoder::new(channels).frame(frame, &mut out).map(|_| out)
}

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut b = [&id[..], &(body.len() as u64).to_be_bytes(), body].concat();
    b.resize(b.len().next_multiple_of(2), 0);
    b
}

/// 包成 DSDIFF：`dst` 是壓縮過的格子，否則是原本的 DSD。
fn dff(channels: usize, frames: &[Vec<u8>], dst: bool) -> Vec<u8> {
    let names: &[&[u8; 4]] = match channels {
        1 => &[b"C   "],
        2 => &[b"SLFT", b"SRGT"],
        3 => &[b"MLFT", b"MRGT", b"C   "],
        4 => &[b"MLFT", b"MRGT", b"LS  ", b"RS  "],
        5 => &[b"MLFT", b"MRGT", b"C   ", b"LS  ", b"RS  "],
        _ => &[b"MLFT", b"MRGT", b"C   ", b"LFE ", b"LS  ", b"RS  "],
    };
    let chnl = [&(channels as u16).to_be_bytes()[..], &names.iter().copied().flatten().copied().collect::<Vec<_>>()].concat();
    let kind: &[u8] = if dst { b"DST \x0bDST Encoded" } else { b"DSD \x0enot compressed" };
    let prop = [b"SND ".to_vec(), chunk(b"FS  ", &2822400u32.to_be_bytes()), chunk(b"CHNL", &chnl), chunk(b"CMPR", kind)].concat();
    let sound = if dst {
        let info = [&(frames.len() as u32).to_be_bytes()[..], &75u16.to_be_bytes()].concat();
        chunk(b"DST ", &[chunk(b"FRTE", &info), frames.iter().flat_map(|f| chunk(b"DSTF", f)).collect()].concat())
    } else {
        chunk(b"DSD ", &frames.concat())
    };
    chunk(b"FRM8", &[b"DSD ".to_vec(), chunk(b"FVER", &[1, 5, 0, 0]), chunk(b"PROP", &prop), sound].concat())
}

/// 用 FFmpeg 解成 PCM；沒有 FFmpeg 或這一版沒有 DST 解碼器就是 None。
fn ffmpeg(file: &[u8]) -> Option<Vec<u8>> {
    let out = Command::new("ffmpeg").args(["-hide_banner", "-decoders"]).output().ok()?;
    if !String::from_utf8_lossy(&out.stdout).contains(" dst ") {
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.dff");
    fs::write(&path, file).unwrap();
    let out = Command::new("ffmpeg").args(["-v", "error", "-xerror", "-i"]).arg(&path).args(["-f", "f32le", "-"]).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
    Some(out.stdout)
}

/// 樣本裡每一格的資料。
fn frames(file: &[u8]) -> Vec<Vec<u8>> {
    let size = |at: usize| u64::from_be_bytes(file[at + 4..at + 12].try_into().unwrap()) as usize;
    let (mut at, mut all) = (16, Vec::new());
    while at + 12 <= file.len() {
        match &file[at..at + 4] {
            b"DST " => at += 12,
            id => {
                if id == b"DSTF" {
                    all.push(file[at + 12..at + 12 + size(at)].to_vec());
                }
                at += 12 + size(at).next_multiple_of(2);
            }
        }
    }
    all
}

#[test]
fn a_real_recording() {
    let Some(path) = std::env::var_os("RONDO_DST_SAMPLE") else { return eprintln!("沒有設 RONDO_DST_SAMPLE，跳過") };
    let file = fs::read(path).unwrap();
    let all = frames(&file);
    let dsd: Vec<_> = all.iter().map(|f| decode(2, f).unwrap()).collect();
    if let Some(theirs) = ffmpeg(&file) {
        assert!(theirs == ffmpeg(&dff(2, &dsd, false)).unwrap(), "和 FFmpeg 不同");
        eprintln!("和 FFmpeg 相同：{} 個位元組的 PCM", theirs.len());
    }
    assert_eq!((dsd.len(), hash(&dsd.concat()).as_str()), (10, "26c76d5b825ffaa3357dd3af423ca79a0a07245b"));
}

/// 存下來的格子，解出來的雜湊是和 FFmpeg 對過的；沒有 FFmpeg 的電腦也驗得到。
#[test]
fn a_kept_frame() {
    let f = include_bytes!("fixtures/dst/stereo.dst");
    assert_eq!(hash(&decode(2, f).unwrap()), "c35fd22e0c81733473e31bf49f7a2e26e91bb113");
}

/// FFmpeg 讀得懂的寫法：先證明編碼器是對的，再證明解得回來。
#[test]
fn ffmpeg_agrees() {
    let r = &mut Rng::with_seed(7);
    for channels in 1..=6 {
        for round in 0..rounds(2) {
            let mut dst = Vec::new();
            let mut dsd = Vec::new();
            for _ in 0..12 {
                let one = sound(channels, 1, r.u64(..));
                let mut plan = Plan::random(channels, r.u64(..), false);
                // FFmpeg 對沒有壓縮的格子每四個位元組才讀一個（它自己的錯，6.1 到 9.1 都是），不能拿來對
                plan.plain = false;
                let f = encode_with(&one, channels, &plan);
                assert!(decode(channels, &f).unwrap() == one, "{channels} 聲道第 {round} 回");
                dst.push(f);
                dsd.push(one);
            }
            let Some(theirs) = ffmpeg(&dff(channels, &dst, true)) else { return eprintln!("沒有 FFmpeg，跳過") };
            assert!(!theirs.is_empty() && theirs == ffmpeg(&dff(channels, &dsd, false)).unwrap(), "{channels} 聲道第 {round} 回和 FFmpeg 不同");
        }
    }
}

/// 所有寫法的亂數組合，包括 FFmpeg 不支援的多區段。
#[test]
fn everything_comes_back() {
    let r = &mut Rng::with_seed(11);
    for channels in 1..=6 {
        let mut d = Decoder::new(channels);
        let mut out = vec![0; FRAME * channels];
        for _ in 0..rounds([0, 60, 90, 20, 15, 15, 15][channels]) {
            let (a, b) = (r.u64(..), r.u64(..));
            let dsd = sound(channels, 1, a);
            let f = encode(&dsd, channels, b);
            d.frame(&f, &mut out).unwrap_or_else(|e| panic!("{channels} 聲道 {a} {b}：{e}"));
            assert!(out == dsd, "{channels} 聲道 {a} {b}：{:?}", Plan::random(channels, b, true));
        }
    }
}

/// 每一種係數寫法都走過一次，包括最長、最短、極端的係數。
#[test]
fn every_coefficient_coding() {
    let dsd = sound(2, 1, 3);
    let ways: Vec<Coding> = std::iter::once(None).chain((0..24).map(|i| Some((i / 8, i as u32 % 8)))).collect();
    for way in ways {
        for (order, wild, size) in [(128, false, 64), (128, true, 3), (33, false, 2), (3, true, 40), (1, false, 64)] {
            let mut p = Plan::simple(2);
            p.orders = vec![(order, wild, way)];
            p.sizes = vec![(size, way)];
            assert!(decode(2, &encode_with(&dsd, 2, &p)).unwrap() == dsd, "{way:?} {order} {wild} {size}");
        }
    }
}

/// 只有一格的機率表有兩種讀法，兩種都要解得對。
#[test]
fn a_table_of_one() {
    let cut = Cut { unit: 1, lens: vec![vec![FRAME]; 2], maps: vec![vec![0], vec![1]], share: (true, true) };
    for seed in 0..rounds(20) as u64 {
        for write_single in [false, true] {
            let mut p = Plan::simple(2);
            p.tables = cut.clone();
            p.sizes = vec![(1, None), (20, Some((0, 2)))];
            p.write_single = write_single;
            let dsd = sound(2, 1, seed);
            assert!(decode(2, &encode_with(&dsd, 2, &p)).unwrap() == dsd, "{seed} {write_single}");
        }
    }
}

#[test]
fn it_really_compresses() {
    let dsd = sound(2, 1, 5);
    let f = encode_with(&dsd, 2, &Plan::simple(2));
    assert!(f.len() * 10 < dsd.len() * 8, "{} → {}", dsd.len(), f.len());
}

/// 壞資料：只能是錯誤或亂掉的聲音，不能當掉，也不能久。
#[test]
fn bad_data_is_harmless() {
    let r = &mut Rng::with_seed(13);
    let good: Vec<_> = (0..60).map(|i| (i % 6 + 1, encode(&sound(i % 6 + 1, 1, i as u64), i % 6 + 1, i as u64))).collect();
    let mut decoders: Vec<_> = (0..8).map(Decoder::new).collect();
    let (mut worst, mut ok, n) = (Duration::ZERO, 0, rounds(4000));
    let mut out = vec![0; FRAME * 8];
    for i in 0..n {
        let (mut channels, f) = &good[r.usize(0..good.len())];
        let mut f = f.clone();
        match i % 5 {
            // 全部亂數；開頭改成看起來像壓縮過的
            0 => {
                f.truncate(r.usize(0..600));
                r.fill(&mut f);
                if let Some(b) = f.first_mut() {
                    *b |= if r.bool() { 0x80 } else { 0xf8 };
                }
            }
            1 => f.truncate(r.usize(0..f.len())),
            // 表頭附近翻幾個位元
            2 => (0..r.usize(1..4)).for_each(|_| {
                let at = r.usize(0..f.len().min(40));
                f[at] ^= 1 << r.u8(0..8);
            }),
            3 => (0..r.usize(1..20)).for_each(|_| {
                let at = r.usize(0..f.len());
                f[at] ^= 1 << r.u8(0..8);
            }),
            _ => {
                channels = r.usize(0..8);
                let at = r.usize(0..f.len());
                let fill = *r.choice(&[0, 0xff, 0xaa]).unwrap();
                f[at..].fill(fill);
            }
        }
        let start = Instant::now();
        ok += decoders[channels].frame(&f, &mut out[..FRAME * channels]).is_ok() as usize;
        worst = worst.max(start.elapsed());
    }
    eprintln!("壞資料 {n} 次，{ok} 次解出（亂掉的）聲音，最久 {worst:?}");
    assert!(worst < Duration::from_secs(2), "{worst:?}");
    assert!(Decoder::new(2).frame(&good[1].1, &mut []).is_err());
}

/// 速度：印出是即時的幾倍；只擋慢得離譜的，測試機可能很忙。
#[test]
fn faster_than_playing() {
    let dsd = sound(2, 1, 5);
    let mut p = Plan::simple(2);
    p.filters.maps = vec![vec![0], vec![1]];
    p.tables.maps = p.filters.maps.clone();
    p.orders = vec![(128, false, None); 2];
    p.sizes = vec![(64, None); 2];
    let mut all = vec![encode_with(&dsd, 2, &p)];
    if let Some(path) = std::env::var_os("RONDO_DST_SAMPLE") {
        all.extend(frames(&fs::read(path).unwrap()));
    }
    let (mut d, mut out) = (Decoder::new(2), vec![0; FRAME * 2]);
    for (name, set) in [("自己編的，128 階", &all[..1]), ("樣本", &all[1..])] {
        if set.is_empty() {
            continue;
        }
        let n = 300;
        let start = Instant::now();
        for f in set.iter().cycle().take(n) {
            d.frame(f, &mut out).unwrap();
        }
        let speed = n as f64 / 75.0 / start.elapsed().as_secs_f64();
        eprintln!("{name}：即時的 {speed:.1} 倍");
        assert!(speed > 2.0, "{speed}");
    }
}

/// 重新產生 fixtures/dst/stereo.dst 時才用。
#[test]
#[ignore]
fn keep_a_frame() {
    let mut p = Plan::simple(2);
    p.filters.maps = vec![vec![0], vec![1]];
    p.orders = vec![(24, false, Some((1, 3))), (17, false, Some((2, 4)))];
    p.half = vec![true, false];
    let dsd = sound(2, 1, 5);
    let f = encode_with(&dsd, 2, &p);
    if let Some(theirs) = ffmpeg(&dff(2, std::slice::from_ref(&f), true)) {
        assert!(theirs == ffmpeg(&dff(2, std::slice::from_ref(&dsd), false)).unwrap());
        fs::create_dir_all("tests/fixtures/dst").unwrap();
        fs::write("tests/fixtures/dst/stereo.dst", &f).unwrap();
        eprintln!("{} {}", f.len(), hash(&dsd));
    }
}