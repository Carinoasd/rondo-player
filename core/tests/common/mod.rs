#![allow(dead_code)]
//! 測試共用：外部工具與合成音檔。
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 找不到工具就略過；CI 設定 RONDO_REQUIRE 後改為失敗，不會悄悄少測。
fn missing(what: &str) {
    assert!(std::env::var_os("RONDO_REQUIRE").is_none(), "找不到 {what}");
    eprintln!("略過：找不到 {what}");
}

pub fn has_ffmpeg() -> bool {
    let ok = Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if !ok {
        missing("ffmpeg");
    }
    ok
}

pub fn mpv() -> Option<PathBuf> {
    let p = rondo_core::player::find_mpv();
    if p.is_none() {
        missing("mpv");
    }
    p.filter(|_| has_ffmpeg())
}

/// 測試裡的相對路徑都用 `/`；資料庫裡是系統的寫法。
pub fn at(root: &Path, p: &str) -> PathBuf {
    root.join(p).components().collect()
}

/// 改資料夾的名字。Windows 上裡面有檔案正被讀取時不能改，等讀完再試。
pub fn mv(from: &Path, to: &Path) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while let Err(e) = std::fs::rename(from, to) {
        assert!(cfg!(windows) && std::time::Instant::now() < end, "{}：{e}", from.display());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

pub fn make(path: &Path, seconds: f64, freq: u32, tags: &[(&str, &str)]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut c = Command::new("ffmpeg");
    c.args(["-v", "error", "-y", "-f", "lavfi", "-i", &format!("sine=f={freq}:d={seconds}")]);
    for (k, v) in tags {
        c.args(["-metadata", &format!("{k}={v}")]);
    }
    assert!(c.arg(path).stdin(Stdio::null()).status().unwrap().success());
}

/// 不靠 ffmpeg 的小 WAV：8 kHz 8 bit，tag 放在 id3 區塊。`seed` 不同內容就不同。
pub fn wav(path: &Path, seconds: f64, seed: u8, tags: &[(&str, &str)]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, wav_bytes(seconds, seed, tags)).unwrap();
}

pub fn wav_bytes(seconds: f64, seed: u8, tags: &[(&str, &str)]) -> Vec<u8> {
    let id3 = id3(3, &tags.iter().map(|(k, v)| (*k, v.as_bytes().to_vec())).collect::<Vec<_>>());
    let data = vec![seed; (seconds * 8000.0) as usize / 2 * 2];
    let fmt = [&1u16.to_le_bytes()[..], &1u16.to_le_bytes(), &8000u32.to_le_bytes(), &8000u32.to_le_bytes(), &1u16.to_le_bytes(), &8u16.to_le_bytes()].concat();
    let mut body = b"WAVE".to_vec();
    for (id, b) in [(b"fmt ", &fmt), (b"data", &data), (b"id3 ", &id3)] {
        body.extend([id.as_slice(), &(b.len() as u32).to_le_bytes(), b].concat());
        if b.len() % 2 == 1 {
            body.push(0);
        }
    }
    [b"RIFF".as_slice(), &(body.len() as u32).to_le_bytes(), &body].concat()
}

/// ID3v2.4；`enc` 是每個欄位標的編碼，內容照原樣放進去。歌詞的內容前面要有語言與說明（`jpn\0`）。
pub fn id3(enc: u8, tags: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut frames = Vec::new();
    for (k, v) in tags {
        let id = match *k { "title" => "TIT2", "artist" => "TPE1", "album" => "TALB", "albumartist" => "TPE2", "track" => "TRCK", "disc" => "TPOS", "date" => "TDRC", "genre" => "TCON", "composer" => "TCOM", "label" => "TPUB", "artist_sort" => "TSOP", "title_sort" => "TSOT", "lyrics" => "USLT", k => panic!("{k}") };
        let body = [&[enc], v.as_slice()].concat();
        frames.extend([id.as_bytes(), &synch(body.len()), &[0, 0], &body].concat());
    }
    [b"ID3\x04\0\0".as_slice(), &synch(frames.len()), &frames].concat()
}

/// 沒有聲音內容的小 MP3，前後接上標籤。
pub fn mp3(head: &[u8], tail: &[u8]) -> Vec<u8> {
    [head, &[&[0xffu8, 0xfb, 0x90, 0][..], &[0; 413]].concat().repeat(8), tail].concat()
}

/// 只有檔頭與 APE 標籤的 WavPack（`wv`）或 Monkey's Audio（`ape`），44.1 kHz、16 bit。標籤的內容照原樣放，可以不是 UTF-8。
pub fn lossless(ext: &str, seconds: u32, tags: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = vec![0; if ext == "wv" { 32 } else { 76 }];
    let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
    if ext == "wv" {
        put(0, b"wvpk");
        put(12, &(seconds * 44100).to_le_bytes());
        put(24, &(9u32 << 23 | 1).to_le_bytes());
    } else {
        put(0, b"MAC ");
        put(4, &3990u16.to_le_bytes());
        // 一個區塊剛好一秒
        for (at, n) in [(56, 44100), (60, 44100), (64, seconds), (68, 16), (72, 44100)] {
            put(at, &n.to_le_bytes());
        }
    }
    [b, ape(tags)].concat()
}

/// APE 標籤；內容照原樣放，可以不是 UTF-8。
pub fn ape(tags: &[(&str, &[u8])]) -> Vec<u8> {
    let items: Vec<u8> = tags.iter().flat_map(|(k, v)| [&(v.len() as u32).to_le_bytes()[..], &[0; 4], k.as_bytes(), &[0], v].concat()).collect();
    [&items[..], b"APETAGEX", &2000u32.to_le_bytes(), &(items.len() as u32 + 32).to_le_bytes(), &(tags.len() as u32).to_le_bytes(), &[0; 12]].concat()
}

/// 沒有聲音內容的小 M4A，長度寫在 `mvhd`。`----:` 開頭的是自訂欄位，其他是官方的位置（`©nam`、`aART`）；同一個名稱可以重複。
pub fn m4a(seconds: u32, tags: &[(&str, &str)]) -> Vec<u8> {
    let atom = |name: &[u8], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes()[..], name, body].concat();
    let items: Vec<u8> = tags.iter().flat_map(|(k, v)| {
        let data = atom(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0], v.as_bytes()].concat());
        match k.strip_prefix("----:") {
            Some(name) => atom(b"----", &[atom(b"mean", b"\0\0\0\0com.apple.iTunes"), atom(b"name", &[&[0; 4], name.as_bytes()].concat()), data].concat()),
            None => atom(&k.chars().map(|c| c as u8).collect::<Vec<_>>(), &data),
        }
    }).collect();
    let length = [&[0; 12][..], &1000u32.to_be_bytes(), &(seconds * 1000).to_be_bytes(), &[0; 80]].concat();
    let meta = atom(b"meta", &[&[0; 4][..], &atom(b"ilst", &items)].concat());
    [atom(b"ftyp", b"M4A mp42"), atom(b"moov", &[atom(b"mvhd", &length), atom(b"udta", &meta)].concat())].concat()
}

/// ID3v1：每欄三十個位元組，太長就切斷。
pub fn id3v1(fields: [&[u8]; 3]) -> Vec<u8> {
    let part = |b: &[u8]| [&b[..b.len().min(30)], &vec![0; 30 - b.len().min(30)]].concat();
    [&b"TAG"[..], &part(fields[0]), &part(fields[1]), &part(fields[2]), b"2004", &[0; 30], &[255]].concat()
}

fn synch(n: usize) -> [u8; 4] {
    [(n >> 21 & 127) as u8, (n >> 14 & 127) as u8, (n >> 7 & 127) as u8, (n & 127) as u8]
}
