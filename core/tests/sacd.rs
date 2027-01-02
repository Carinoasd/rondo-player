//! SACD 的 ISO：目錄、逐位元讀回聲音、不是 SACD 的不收、壞檔。測試檔都是自己做的，見 `common/sacd.rs`。
mod common;
#[path = "common/sacd.rs"]
mod maker;
#[path = "common/dst_encoder.rs"]
mod encoder;
use maker::{song, Disc, How, Song, Tone, FRAME, SECTOR};
use rondo_core::sacd::frames::{self, Reader};
use rondo_core::sacd::{self, Stop};
use rondo_core::library as lib;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const ALL: [How; 2] = [How::ThreeIn14, How::ThreeIn16];

struct Made {
    _dir: tempfile::TempDir,
    path: PathBuf,
    frames: Vec<Vec<u8>>,
}

fn made(d: &Disc, edit: impl FnOnce(&mut Vec<u8>)) -> Made {
    let dir = tempfile::tempdir().unwrap();
    let frames = Tone::new(440.0, 1000.0, 0.4).frames(d.frames());
    let mut b = maker::iso(d, &maker::plain(&frames));
    edit(&mut b);
    let path = dir.path().join("音樂/碟.iso");
    maker::write(&path, &b);
    Made { _dir: dir, path, frames }
}

fn three() -> Vec<Song> {
    vec![song("One", 0, 90), song("Two", 90, 60), song("Three", 160, 75)]
}

/// 每一格都和放進去的相同，照順序讀、跳著讀都一樣。
fn same(m: &Made, d: &frames::Disc) {
    let mut r = Reader::new(d).unwrap();
    for (i, f) in m.frames.iter().enumerate() {
        let (got, real) = r.frame(i as i64).unwrap();
        assert!(real && got[..] == f[..], "第 {i} 格");
    }
    let mut rng = fastrand::Rng::with_seed(7);
    for _ in 0..300 {
        let i = rng.usize(..m.frames.len());
        let (got, real) = r.frame(i as i64).unwrap();
        assert!(real && got[..] == m.frames[i][..], "跳到第 {i} 格");
    }
    for i in [-1, m.frames.len() as i64, i64::MAX, i64::MIN] {
        assert!(!r.frame(i).unwrap().1);
    }
}

#[test]
fn reads_every_bit_back() {
    for how in ALL {
        let mut d = Disc::new(how, three());
        d.multi = true;
        for raw in [false, true] {
            let m = made(&d, |b| if raw { *b = maker::raw(b) });
            let x = frames::Disc::open(&m.path).unwrap();
            assert_eq!((x.frames, x.toc.tracks.len(), x.toc.dst), (235, 3, false), "{how:?}");
            // 中間的空白算在前一首
            assert_eq!((x.cut(0), x.cut(1), x.cut(2)), ((0, 90), (90, 160), (160, 235)));
            same(&m, &x);
        }
    }
}

#[test]
fn names_in_every_language() {
    let mut d = Disc::new(How::ThreeIn14, three());
    let (sjis, big5) = (|s: &str| encoding_rs::SHIFT_JIS.encode(s).0.into_owned(), |s: &str| encoding_rs::BIG5.encode(s).0.into_owned());
    d.langs = vec![3, 6];
    d.album = vec![sjis("表示の歌集"), big5("歌曲集")];
    d.artist = vec![Vec::new(), big5("歌手")];
    d.label = vec![sjis("レーベル")];
    d.set = (3, 2);
    d.songs[0].text = vec![(1, vec![sjis("ソ"), big5("甲")]), (0x81, vec![sjis("ｿ")]), (2, vec![sjis("歌う人")]), (3, vec![sjis("書く人")]), (4, vec![sjis("作る人")]), (5, vec![sjis("編む人")])];
    d.songs[1].text = vec![(1, vec![Vec::new(), big5("乙")])];
    d.songs[2].text = vec![(6, vec![sjis("ひとこと\u{19}")]), (1, vec![sjis("三\u{19}番")])];
    (d.songs[0].isrc, d.songs[0].genre) = ("JPAB00412345".into(), 26);
    let m = made(&d, |_| {});
    let l = sacd::songs(&m.path).unwrap();
    assert_eq!(l.iter().map(|x| x.0).collect::<Vec<_>>(), [1, 2, 3]);
    let want = json!({"ok": true, "dur": 1.2, "rate": 2822400, "bits": 1, "cue": [0, 90], "year": 2004, "track": 1, "disc": 2, "artist": ["歌う人"], "albumartist": ["歌手"], "composer": ["作る人"],
        "lyricist": ["書く人"], "arranger": ["編む人"], "title": "ソ", "album": "表示の歌集", "genre": "Soundtrack", "label": "レーベル", "catalog": "TEST-0001", "isrc": "JPAB00412345"});
    assert_eq!(l[0].1, want);
    assert_eq!((&l[1].1["title"], &l[1].1["artist"], &l[1].1["genre"], &l[2].1["title"]), (&json!("乙"), &json!(["歌手"]), &json!("Jazz"), &json!("三 番")));
}

#[test]
fn tracks_up_to_the_limit() {
    let songs: Vec<Song> = (0..255).map(|i| song(&format!("Song number {i} with a long name"), i * 3, 3)).collect();
    let m = made(&Disc::new(How::ThreeIn14, songs), |_| {});
    let l = sacd::songs(&m.path).unwrap();
    assert_eq!((l.len(), &l[254].1["title"], &l[254].1["cue"]), (255, &json!("Song number 254 with a long name"), &json!([762, 765])));
}

/// 時間碼不是從 0 開始、和目錄寫的差一段：以磁區裡的為準。
#[test]
fn times_that_start_elsewhere() {
    let mut d = Disc::new(How::ThreeIn14, three());
    d.base = 150;
    let m = made(&d, |_| {});
    let x = frames::Disc::open(&m.path).unwrap();
    assert_eq!((x.frames, x.cut(0), x.cut(2)), (385, (150, 240), (310, 385)));
    let mut r = Reader::new(&x).unwrap();
    assert!(!r.frame(149).unwrap().1);
    assert_eq!(r.frame(150).unwrap().0[..], m.frames[0][..]);
}

#[test]
fn backups_of_the_directory() {
    let d = Disc::new(How::ThreeIn14, three());
    for edit in [&(|b: &mut Vec<u8>| b[510 * SECTOR..520 * SECTOR].fill(0xaa)) as &dyn Fn(&mut Vec<u8>), &|b| b[510 * SECTOR..530 * SECTOR].fill(0), &|b| b[540 * SECTOR..541 * SECTOR].fill(7)] {
        let m = made(&d, |b| edit(b));
        same(&m, &frames::Disc::open(&m.path).unwrap());
    }
}

/// 一段讀不懂：那幾格沒有聲音，前後照常。
#[test]
fn a_bad_patch_is_silent() {
    let m = made(&Disc::new(How::ThreeIn14, vec![song("One", 0, 600)]), |_| {});
    let x = frames::Disc::open(&m.path).unwrap();
    let mut b = std::fs::read(&m.path).unwrap();
    let at = x.toc.first as usize + 14 * 100 / 3 * 3;
    b[at * SECTOR..(at + 40) * SECTOR].fill(0xff);
    maker::write(&m.path, &b);
    let mut r = Reader::new(&x).unwrap();
    let lost: Vec<usize> = (0..600).filter(|i| !r.frame(*i as i64).unwrap().1).collect();
    assert!((8..=12).contains(&lost.len()) && lost.windows(2).all(|w| w[1] == w[0] + 1), "{lost:?}");
    for i in (0..600).rev() {
        let (got, real) = r.frame(i as i64).unwrap();
        assert_eq!(real, !lost.contains(&i));
        assert!(if real { got[..] == m.frames[i][..] } else { got.iter().all(|x| *x == 0x69) });
    }
}

#[test]
fn what_cannot_be_played() {
    let why = |m: &Made| frames::Disc::open(&m.path).unwrap_err();
    let d = Disc::new(How::ThreeIn14, three());
    let sound = |b: &Vec<u8>| (0..b.len() / SECTOR).position(|i| b[i * SECTOR..].starts_with(b"SACDTTxt")).unwrap() + 1;
    // 沒有解密：磁區整個是亂的，或只有聲音是亂的
    let locked = made(&d, |b| { let at = sound(b) * SECTOR; let mut r = fastrand::Rng::with_seed(1); b[at..].iter_mut().for_each(|x| *x = r.u8(..)) });
    let hidden = made(&d, |b| {
        let (at, mut r) = (sound(b), fastrand::Rng::with_seed(2));
        for i in at..at + 235 * 14 / 3 {
            b[i * SECTOR + 32..(i + 1) * SECTOR].iter_mut().for_each(|x| *x = r.u8(..));
        }
    });
    for m in [&locked, &hidden] {
        assert_eq!(why(m), Stop::Bad("這個 SACD ISO 還有保護，不能播放"));
    }
    let multi = made(&Disc { stereo: false, multi: true, ..d.clone() }, |_| {});
    assert_eq!(why(&multi), Stop::Bad("SACD 沒有雙聲道的內容"));
    let short = made(&d, |b| b.truncate(545 * SECTOR));
    assert!(matches!(why(&short), Stop::Bad(_)));
    // 少了後面的：前面照樣能聽
    let half = made(&d, |b| { let at = sound(b); b.truncate((at + 14 * 40) * SECTOR) });
    let x = frames::Disc::open(&half.path).unwrap();
    assert_eq!((x.toc.tracks.len(), x.frames), (2, 120));
}

fn others(dir: &Path) {
    let mut data = vec![0; 600 * SECTOR];
    data[16 * SECTOR..16 * SECTOR + 7].copy_from_slice(b"\x01CD001\x01");
    let mut udf = data.clone();
    udf[17 * SECTOR..17 * SECTOR + 7].copy_from_slice(b"\0BEA01\x01");
    let mut r = fastrand::Rng::with_seed(3);
    for (n, b) in [("資料", data), ("影片", udf), ("亂的", (0..600 * SECTOR).map(|_| r.u8(..)).collect()), ("空的", vec![]), ("很小", b"SACDMTOC".repeat(20))] {
        maker::write(&dir.join(format!("{n}.iso")), &b);
    }
}

#[test]
fn other_images_are_not_sacds() {
    let dir = tempfile::tempdir().unwrap();
    others(dir.path());
    for f in std::fs::read_dir(dir.path()).unwrap() {
        let p = f.unwrap().path();
        assert_eq!(frames::Disc::open(&p).unwrap_err(), Stop::Other, "{p:?}");
    }
}

/// 目錄與聲音隨便改：不能當掉、不能卡住，讀得到的格數有上限。
#[test]
fn hostile_images() {
    let m = made(&Disc::new(How::ThreeIn14, three()), |_| {});
    let good = std::fs::read(&m.path).unwrap();
    let mut r = fastrand::Rng::with_seed(11);
    let (mut opened, mut worst) = (0, std::time::Duration::ZERO);
    for turn in 0..3000 {
        let mut b = good.clone();
        let toc = turn % 3 > 0;
        for _ in 0..r.usize(1..12) {
            let at = if toc { r.usize(510 * SECTOR..550 * SECTOR) } else { r.usize(548 * SECTOR..b.len()) };
            match r.u8(..4) {
                0 => b[at] = r.u8(..),
                1 => b[at] = 0xff,
                2 => b[at] ^= 1 << r.u8(..8),
                _ => { let n = r.usize(1..64).min(b.len() - at); b[at..at + n].fill(r.u8(..)) }
            }
        }
        // 重要的數字改成極端值
        if toc {
            for _ in 0..r.usize(..4) {
                let at = [510, 520, 530, 540][r.usize(..4)] * SECTOR + r.usize(16..136);
                b[at] = [0, 1, 0x7f, 0xff][r.usize(..4)];
            }
        }
        if r.u8(..8) == 0 {
            b.truncate(r.usize(..b.len()));
        }
        maker::write(&m.path, &b);
        let t = std::time::Instant::now();
        if let Ok(d) = frames::Disc::open(&m.path) {
            opened += 1;
            assert!(d.frames <= 256 * 60 * 75 && !d.toc.tracks.is_empty());
            (0..d.toc.tracks.len()).for_each(|i| { let c = d.cut(i); assert!(c.0 >= 0 && c.0 < c.1 && c.1 <= d.frames, "{c:?} {}", d.frames) });
            let mut x = Reader::new(&d).unwrap();
            for i in [0, d.frames / 3, d.frames - 1, r.i64(0..d.frames)] {
                assert_eq!(x.frame(i).unwrap().0.len(), FRAME);
            }
        }
        worst = worst.max(t.elapsed());
    }
    assert!(opened > 500 && worst < std::time::Duration::from_secs(2), "{opened} {worst:?}");
}

/// 掃描之後：一首一首，不是 SACD 的不在，播不了的說原因。
#[test]
fn a_library_with_discs() {
    let m = made(&Disc::new(How::ThreeIn16, three()), |_| {});
    let root = m.path.parent().unwrap();
    others(root);
    let locked = made(&Disc::new(How::ThreeIn14, three()), |b| { let n = b.len(); b[546 * SECTOR..n].fill(0x5a) });
    std::fs::copy(&locked.path, root.join("鎖住.iso")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (db, cache) = (dir.path().join("library.db"), dir.path().join("cache"));
    let scan = || { lib::scan(&db, &cache, &[root.to_string_lossy().into_owned()], &|_, _, _| (), Some(2)).unwrap(); };
    let list = || -> Vec<(String, Value)> {
        let c = lib::connect(&db).unwrap();
        let mut q = c.prepare("SELECT path,json(tags) FROM files ORDER BY path").unwrap();
        q.query_map([], |r| Ok((r.get::<_, String>(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap()))).unwrap().map(Result::unwrap).collect()
    };
    scan();
    let l = list();
    let names: Vec<&str> = l.iter().map(|x| x.0.rsplit(std::path::MAIN_SEPARATOR).next().unwrap()).collect();
    assert_eq!(names, ["碟.iso|01", "碟.iso|02", "碟.iso|03", "鎖住.iso"]);
    assert_eq!((&l[1].1["title"], &l[1].1["cue"], &l[3].1["ok"], &l[3].1["err"]), (&json!("Two"), &json!([90, 160]), &json!(false), &json!("這個 SACD ISO 還有保護，不能播放")));
    // 再掃一次不變；換成別的內容就跟著變
    scan();
    assert_eq!(list(), l);
    std::fs::copy(root.join("資料.iso"), &m.path).unwrap();
    scan();
    assert_eq!(list().len(), 1);
}

/// 一整段的 PCM。切成幾塊讀都一樣，和直接轉換整段 DSD 相同。
#[test]
fn looks_like_one_long_file() {
    use rondo_core::sacd::{pcm, serve::View};
    let m = made(&Disc::new(How::ThreeIn14, three()), |_| {});
    let d = std::sync::Arc::new(frames::Disc::open(&m.path).unwrap());
    let mut v = View::new(d).unwrap();
    let (mut all, mut at) = (Vec::new(), 0);
    while at < v.len() {
        let b = v.part(at).unwrap();
        assert!(!b.is_empty());
        at += b.len() as u64;
        all.extend(b);
    }
    assert!(v.part(at).unwrap().is_empty() && at as usize == all.len());
    let edge = vec![0x69; pcm::EDGE * 2];
    let mut want = vec![0f32; 235 * FRAME];
    pcm::convert(&[&edge[..], &m.frames.concat(), &edge].concat(), &mut want);
    let head = all.len() - want.len() * 4;
    assert!(all[head..].as_chunks::<4>().0.iter().zip(&want).all(|(a, b)| *a == b.to_le_bytes()));
    let mut r = fastrand::Rng::with_seed(5);
    for _ in 0..200 {
        let at = r.usize(..all.len());
        let b = v.part(at as u64).unwrap();
        assert_eq!(b[..], all[at..at + b.len()]);
    }
}

fn decode(mpv: &Path, file: &str, more: &[String], to: &Path) -> Vec<f32> {
    let ok = std::process::Command::new(mpv).args(["--no-config", "--no-terminal", "--no-video", "--audio-format=float", "--ao=pcm"]).args(rondo_core::player::SAFE_OPEN).args(more)
        .arg(format!("--ao-pcm-file={}", to.display())).args(["--", file]).env_remove("http_proxy").env_remove("HTTP_PROXY").status().unwrap();
    assert!(ok.success());
    let b = std::fs::read(to).unwrap();
    let at = b.windows(4).position(|w| w == b"data").unwrap() + 8;
    b[at..].as_chunks::<4>().0.iter().map(|x| f32::from_le_bytes([x[0], x[1], x[2], x[3]])).collect()
}

/// 交給真的 mpv：和同一段聲音的 DSF 一樣大聲、一樣長，跳到中間的位置也對。
#[test]
fn mpv_plays_it_like_a_dsf() {
    let Some(mpv) = common::mpv() else { return };
    let m = made(&Disc::new(How::ThreeIn14, vec![song("One", 0, 450)]), |_| {});
    let (dir, url) = (m.path.parent().unwrap(), sacd::url(&m.path.to_string_lossy()).unwrap());
    maker::write(&dir.join("a.dsf"), &maker::dsf(&m.frames));
    let rate = ["--audio-samplerate=176400".to_string()];
    let iso = decode(&mpv, &url, &rate, &dir.join("a.wav"));
    let dsf = decode(&mpv, &dir.join("a.dsf").to_string_lossy(), &rate, &dir.join("b.wav"));
    assert!(iso.len().abs_diff(6 * 176_400 * 2) < 600 && iso.len().abs_diff(dsf.len()) < 600, "{} {}", iso.len(), dsf.len());
    let level = |x: &[f32], c: usize| (x[100_000..1_900_000].iter().skip(c).step_by(2).map(|v| f64::from(*v).powi(2)).sum::<f64>() / 900_000.0).sqrt();
    for c in 0..2 {
        let (a, b) = (level(&iso, c), level(&dsf, c));
        assert!((20.0 * (a / b).log10()).abs() < 0.02 && a > 0.2, "{a} {b}");
    }
    // 不重新取樣時，跳過去之後每個取樣都相同
    let all = decode(&mpv, &url, &[], &dir.join("a.wav"));
    let part = decode(&mpv, &url, &["--start=3".into(), "--end=5".into()], &dir.join("c.wav"));
    assert_eq!((all.len(), part.len()), (6 * 352_800 * 2, 2 * 352_800 * 2));
    // mpv 自己的捨入可能早一個取樣（3 微秒），一般的 WAV 也一樣
    let base = 3 * 352_800 * 2;
    assert!((-1..=1isize).any(|s| part[2..] == all[(base as isize + s * 2) as usize + 2..][..part.len() - 2]));
}

type Row = (String, Value);

fn scanned(root: &Path, data: &Path) -> Vec<Row> {
    let (db, cache) = (data.join("library.db"), data.join("cache"));
    lib::scan(&db, &cache, &[root.to_string_lossy().into_owned()], &|_, _, _| (), Some(2)).unwrap();
    let c = lib::connect(&db).unwrap();
    let mut q = c.prepare("SELECT path,json(tags) FROM files ORDER BY path").unwrap();
    q.query_map([], |r| Ok((r.get::<_, String>(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap()))).unwrap().map(Result::unwrap).collect()
}

/// 旁邊放了 ISO，原本用 CUE 分好的整軌不能跟著變。
#[test]
fn a_cue_next_to_an_image_stays() {
    if !common::has_ffmpeg() {
        return;
    }
    let m = made(&Disc::new(How::ThreeIn14, three()), |_| {});
    let (dir, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let root = dir.path();
    common::make(&root.join("一/music.flac"), 10.0, 300, &[("album", "甲")]);
    std::fs::write(root.join("一/list.cue"), "FILE \"CDImage.wav\" WAVE\nTRACK 01 AUDIO\nTITLE \"a\"\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nTITLE \"b\"\nINDEX 01 00:05:00\n").unwrap();
    let before = scanned(root, data.path());
    assert_eq!(before.len(), 2);
    std::fs::copy(&m.path, root.join("一/Album.iso")).unwrap();
    maker::write(&root.join("一/data.iso"), &vec![0; 600 * SECTOR]);
    let after = scanned(root, data.path());
    assert_eq!(after.len(), 5);
    assert!(before.iter().all(|b| after.contains(b)));
}

/// 一樣大、時間也一樣的兩片，各是各的。
#[test]
fn twins_are_read_separately() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("音樂");
    let when = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    for (n, title) in [("a", "One"), ("b", "Two")] {
        let m = made(&Disc::new(How::ThreeIn14, vec![song(title, 0, 75), song("x", 75, 75)]), |_| {});
        std::fs::create_dir_all(&root).unwrap();
        std::fs::copy(&m.path, root.join(format!("{n}.iso"))).unwrap();
        std::fs::File::options().write(true).open(root.join(format!("{n}.iso"))).unwrap().set_modified(when).unwrap();
        let l = scanned(&root, dir.path());
        assert_eq!(l[l.len() - 2].1["title"], title);
    }
}

/// 起始磁區寫得早一點的：時間照目錄，歌名和聲音不能錯開。
#[test]
fn early_sectors_do_not_move_the_songs() {
    let m = made(&Disc::new(How::ThreeIn14, vec![song("a", 0, 600), song("b", 600, 600), song("c", 1200, 600)]), |b| {
        let at = (0..b.len() / SECTOR).position(|i| b[i * SECTOR..].starts_with(b"SACDTRL1")).unwrap() * SECTOR;
        for i in 1..3 {
            let p = at + 8 + i * 4;
            let v = u32::from_be_bytes(b[p..p + 4].try_into().unwrap()) - 700;
            b[p..p + 4].copy_from_slice(&v.to_be_bytes());
        }
    });
    let d = frames::Disc::open(&m.path).unwrap();
    assert_eq!((d.cut(0), d.cut(1), d.cut(2)), ((0, 600), (600, 1200), (1200, 1800)));
}

/// 中間一大段是空的（沒有下載完）：跳過去很快，後面照常；大半都沒有的說不完整，不是有保護。
#[test]
fn a_long_hole() {
    let songs = |n: i64| (0..n).map(|i| song(&format!("{i}"), i * 700, 700)).collect::<Vec<_>>();
    let m = made(&Disc::new(How::ThreeIn14, songs(10)), |_| {});
    let d = frames::Disc::open(&m.path).unwrap();
    let good = std::fs::read(&m.path).unwrap();
    let mut b = good.clone();
    let first = d.toc.first as usize;
    let (from, to) = (first + 1400 * 14 / 3, first + 4900 * 14 / 3);
    b[from * SECTOR..to * SECTOR].fill(0);
    maker::write(&m.path, &b);
    let mut r = Reader::new(&d).unwrap();
    let t = std::time::Instant::now();
    let real: Vec<bool> = (0..7000).map(|i| r.frame(i).unwrap().1).collect();
    assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
    let lost = real.iter().filter(|x| !**x).count();
    assert!(real[..1399].iter().all(|x| *x) && real[4905..].iter().all(|x| *x) && (3495..=3506).contains(&lost), "{lost}");
    b[(first + 100) * SECTOR..to * SECTOR].fill(0);
    b[(first + 5600 * 14 / 3) * SECTOR..(first + 6900 * 14 / 3) * SECTOR].fill(0);
    maker::write(&m.path, &b);
    assert_eq!(frames::Disc::open(&m.path).unwrap_err(), Stop::Bad("SACD 的內容不完整"));
}

fn packed(d: &Disc) -> Made {
    let dir = tempfile::tempdir().unwrap();
    let frames = Tone::new(440.0, 1000.0, 0.4).frames(d.frames());
    let coded: Vec<maker::Coded> = frames.iter().enumerate().map(|(i, f)| maker::Coded { dst: true, data: encoder::encode(f, 2, i as u64) }).collect();
    let path = dir.path().join("碟.iso");
    maker::write(&path, &maker::iso(d, &coded));
    Made { _dir: dir, path, frames }
}

/// DST 壓縮的：每一格長短不同，照樣逐位元讀回來，跳著讀也對。
#[test]
fn packed_discs_come_back_bit_for_bit() {
    let m = packed(&Disc::new(How::Dst, three()));
    let x = frames::Disc::open(&m.path).unwrap();
    assert_eq!((x.frames, x.toc.dst, x.cut(1)), (235, true, (90, 160)));
    same(&m, &x);
    // 壞一個磁區只少那一兩格
    let mut b = std::fs::read(&m.path).unwrap();
    let at = (x.toc.first + x.toc.last) as usize / 2;
    b[at * SECTOR..(at + 1) * SECTOR].fill(0);
    maker::write(&m.path, &b);
    let mut r = Reader::new(&x).unwrap();
    let lost = (0..235).filter(|i| !r.frame(*i).unwrap().1).count();
    assert!((1..=4).contains(&lost), "{lost}");
    // 壓縮的內容被改過：不能當掉，也不能卡住
    let mut rng = fastrand::Rng::with_seed(9);
    for _ in 0..60 {
        let mut c = b.clone();
        for _ in 0..200 {
            let i = rng.usize(x.toc.first as usize * SECTOR..c.len());
            c[i] = rng.u8(..);
        }
        maker::write(&m.path, &c);
        let mut r = Reader::new(&x).unwrap();
        for _ in 0..10 {
            r.frame(rng.i64(0..235)).unwrap();
        }
    }
}

/// 很長的 DST：跳到哪裡都只讀附近的內容。
#[test]
fn jumping_in_a_long_packed_disc() {
    let n = 6000;
    let one = Tone::new(440.0, 1000.0, 0.4).frame();
    // 長短差很多，照比例猜會猜偏
    let full: Vec<u8> = std::iter::once(0).chain(one.iter().copied()).collect();
    let small = encoder::encode(&vec![0x69; FRAME], 2, 1);
    let coded: Vec<maker::Coded> = (0..n).map(|i| maker::Coded { dst: true, data: if i % 7 == 0 || i > 4000 { full.clone() } else { small.clone() } }).collect();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("長.iso");
    maker::write(&path, &maker::iso(&Disc::new(How::Dst, vec![song("a", 0, 3000), song("b", 3000, 3000)]), &coded));
    let d = frames::Disc::open(&path).unwrap();
    assert_eq!(d.frames, n);
    let mut r = Reader::new(&d).unwrap();
    let mut rng = fastrand::Rng::with_seed(4);
    let t = std::time::Instant::now();
    for _ in 0..300 {
        let i = rng.i64(0..n);
        let (got, real) = r.frame(i).unwrap();
        assert!(real && if i % 7 == 0 || i > 4000 { got[..] == one[..] } else { got.iter().all(|b| *b == 0x69) }, "{i}");
    }
    assert!(t.elapsed() < std::time::Duration::from_secs(10), "{:?}", t.elapsed());
}

/// 一格的時間壞了一個位元：只少那一格，後面照常。
#[test]
fn one_wrong_time_costs_one_frame() {
    let m = made(&Disc::new(How::ThreeIn14, vec![song("a", 0, 900)]), |_| {});
    let d = frames::Disc::open(&m.path).unwrap();
    let good = std::fs::read(&m.path).unwrap();
    // 第 300 格從第 1400 個磁區開始，時間在標頭與每一段的說明之後
    let s = (d.toc.first as usize + 1400) * SECTOR;
    let at = s + 1 + usize::from(good[s] >> 5) * 2;
    assert_eq!(good[at..at + 3], [0, 4, 0]);
    for (i, bit) in (0..3).flat_map(|i| (0..8).map(move |b| (i, b))) {
        let mut b = good.clone();
        b[at + i] ^= 1 << bit;
        maker::write(&m.path, &b);
        let mut r = Reader::new(&d).unwrap();
        let lost: Vec<i64> = (0..900).filter(|i| !r.frame(*i).unwrap().1).collect();
        assert!(lost.len() <= 2 && lost.iter().all(|x| (299..=300).contains(x)), "{i} {bit} {lost:?}");
    }
}

/// 壓縮的疏密不同、中間壞了一大段：只少壞掉的那一段。
#[test]
fn a_hole_between_loose_and_tight() {
    let one = Tone::new(440.0, 1000.0, 0.4).frame();
    let full: Vec<u8> = std::iter::once(0).chain(one).collect();
    let small = encoder::encode(&vec![0x69; FRAME], 2, 1);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.iso");
    for loose_first in [true, false] {
        let n = 10_000i64;
        let coded: Vec<maker::Coded> = (0..n).map(|i| maker::Coded { dst: true, data: if (i < n / 2) == loose_first { full.clone() } else { small.clone() } }).collect();
        let mut b = maker::iso(&Disc::new(How::Dst, vec![song("a", 0, n)]), &coded);
        maker::write(&path, &b);
        let d = frames::Disc::open(&path).unwrap();
        let first = d.toc.first as usize;
        let from = first + (d.toc.last as usize - first) * 3 / 10;
        // 真的壞掉的是哪幾格：開頭在這一段裡的，和前面跨進來的那一格
        let starts = maker::mux(&coded, How::Dst, 0).1;
        let bad = starts.iter().filter(|s| (from..from + 2000).contains(&(first + **s))).count();
        b[from * SECTOR..(from + 2000) * SECTOR].fill(0);
        maker::write(&path, &b);
        let mut r = Reader::new(&d).unwrap();
        let lost = (0..n).filter(|i| !r.frame(*i).unwrap().1).count();
        assert!((bad..bad + 60).contains(&lost), "{loose_first} {bad} {lost}");
    }
}

/// 倒數第二格壞了，最後一格還在。
#[test]
fn the_last_frame_survives() {
    let m = made(&Disc::new(How::ThreeIn14, vec![song("a", 0, 300)]), |_| {});
    let d = frames::Disc::open(&m.path).unwrap();
    let mut b = std::fs::read(&m.path).unwrap();
    // 第 298 格的開頭在倒數第 10 個磁區
    let s = (0..14).map(|i| (d.toc.first as usize + 1386 + i) * SECTOR).find_map(|s| {
        let (at, n) = (s + 1 + usize::from(b[s] >> 5) * 2, usize::from(b[s] >> 2 & 7));
        (0..n).map(|k| at + k * 3).find(|a| b[*a..*a + 3] == [0, 3, 73])
    }).unwrap();
    b[s] = 9;
    maker::write(&m.path, &b);
    let mut r = Reader::new(&d).unwrap();
    let lost: Vec<i64> = (0..300).filter(|i| !r.frame(*i).unwrap().1).collect();
    assert_eq!(lost, [298]);
}
