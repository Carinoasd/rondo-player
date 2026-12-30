//! 封面放在哪裡都要找得到；找不到時說得出原因，之後補上也要發現。
use rondo_core::sync::{self, Options};
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
mod common;
use common::at;

/// 單色的圖；顏色不同，封面代號就不同。
fn image(kind: image::ImageFormat, shade: u8) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(40, 40, image::Rgb([shade, 90, 200])).write_to(&mut out, kind).unwrap();
    out.into_inner()
}

fn png(shade: u8) -> Vec<u8> {
    image(image::ImageFormat::Png, shade)
}

/// 只有檔頭的 FLAC，可以帶內嵌圖。
fn flac(path: &Path, album: &str, no: u8, pic: Option<&[u8]>) {
    let word = |s: &str| [&(s.len() as u32).to_le_bytes()[..], s.as_bytes()].concat();
    let mut info = vec![0u8; 34];
    info[10..18].copy_from_slice(&((44100u64 << 44) | (1 << 41) | (15 << 36) | (44100 * (no as u64 + 1))).to_be_bytes());
    let tags = [format!("TITLE=曲{no}"), format!("ALBUM={album}"), format!("ARTIST=人{no}"), format!("TRACKNUMBER={no}")];
    let note = [word("x"), (tags.len() as u32).to_le_bytes().to_vec(), tags.iter().flat_map(|t| word(t)).collect()].concat();
    let mut blocks = vec![(0u8, info), (4, note)];
    if let Some(p) = pic {
        blocks.push((6, [&3u32.to_be_bytes()[..], &9u32.to_be_bytes(), b"image/png", &[0; 20], &(p.len() as u32).to_be_bytes(), p].concat()));
    }
    let n = blocks.len();
    let mut out = b"fLaC".to_vec();
    for (i, (kind, b)) in blocks.into_iter().enumerate() {
        out.push(kind | if i + 1 == n { 0x80 } else { 0 });
        out.extend(&(b.len() as u32).to_be_bytes()[1..]);
        out.extend(b);
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, out).unwrap();
}

struct Home {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: PathBuf,
    cache: PathBuf,
}

impl Home {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().to_path_buf();
        fs::create_dir_all(p.join("音樂")).unwrap();
        fs::create_dir_all(p.join("covers")).unwrap();
        Home { _tmp: tmp, root: p.join("音樂"), db: p.join("library.db"), cache: p.join("covers") }
    }
    fn put(&self, path: &str, data: &[u8]) {
        let p = at(&self.root, path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }
    /// 五首沒有內嵌圖的歌。
    fn plain(&self, dir: &str, album: &str) {
        (1..=5).for_each(|i| flac(&at(&self.root, &format!("{dir}/{i}.flac")), album, i, None));
    }
    fn roots(&self) -> Vec<String> {
        vec![self.root.to_str().unwrap().into()]
    }
    fn scan(&self) -> usize {
        sync::scan(&self.db, &self.cache, &self.roots(), &Options::default()).unwrap().covers
    }
    fn touch(&self, path: &str) {
        sync::refresh(&self.db, &self.cache, &self.roots(), &[at(&self.root, path).to_str().unwrap().into()], &Options::default()).unwrap();
    }
    fn sql(&self) -> Connection {
        rondo_core::library::open(&self.db).unwrap()
    }
    fn cover(&self, album: &str) -> Option<String> {
        self.sql().query_row("SELECT cover FROM albums WHERE title=? AND n>0", [album], |r| r.get(0)).unwrap()
    }
    fn why(&self, album: &str) -> String {
        let r = rondo_core::tidy::report(&rondo_core::library::connect(&self.db).unwrap(), false).unwrap();
        let x = r["cover"].as_array().unwrap().iter().find(|x| x["album"]["title"] == album).unwrap_or_else(|| panic!("{album} 不在清單裡")).clone();
        x["why"].as_str().unwrap_or_default().to_string()
    }
}

fn code(data: &[u8]) -> Option<String> {
    use sha1::Digest;
    Some(sha1::Sha1::digest(data).iter().map(|b| format!("{b:02x}")).collect::<String>()[..20].into())
}

#[test]
fn covers_are_found_wherever_they_are() {
    let h = Home::new();
    let (good, other, broken) = (png(1), png(2), b"\x89PNG\r\n\x1a\nxxxx".to_vec());
    // 只有後面的歌有內嵌圖
    h.plain("後面", "後面");
    flac(&at(&h.root, "後面/5.flac"), "後面", 5, Some(&good));
    // 第一首的內嵌圖壞了：換下一首，或資料夾裡的
    h.plain("壞一首", "壞一首");
    flac(&at(&h.root, "壞一首/1.flac"), "壞一首", 1, Some(&broken));
    flac(&at(&h.root, "壞一首/2.flac"), "壞一首", 2, Some(&good));
    h.plain("壞內嵌", "壞內嵌");
    (1..=5).for_each(|i| flac(&at(&h.root, &format!("壞內嵌/{i}.flac")), "壞內嵌", i, Some(&broken)));
    h.put("壞內嵌/cover.png", &good);
    // 資料夾裡第一張壞了
    h.plain("壞一張", "壞一張");
    h.put("壞一張/cover.jpg", b"not an image");
    h.put("壞一張/z.png", &good);
    // 多片裝：圖在各片的資料夾裡
    h.plain("多片/Disc 1", "多片");
    h.plain("多片/Disc 2", "多片");
    h.put("多片/Disc 1/cover.png", &good);
    // 掃圖資料夾；背面、側標不是封面
    h.plain("掃圖", "掃圖");
    h.put("掃圖/Scans/Back.png", &other);
    h.put("掃圖/Scans/Front.png", &good);
    h.plain("手冊", "手冊");
    h.put("手冊/BK/01.png", &good);
    h.put("手冊/BK/02.png", &other);
    // 音檔放在格式的子資料夾
    h.plain("格式/FLAC 24bit 96kHz", "格式");
    h.put("格式/cover.png", &good);
    // 別的寫法與格式
    h.plain("點陣", "點陣");
    let bmp = image(image::ImageFormat::Bmp, 1);
    h.put("點陣/cover.bmp", &bmp);
    h.plain("照片", "照片");
    let jpg = image(image::ImageFormat::Jpeg, 1);
    h.put("照片/Folder.JFIF", &jpg);
    h.scan();
    let bad: Vec<_> = [("後面", &good), ("壞一首", &good), ("壞內嵌", &good), ("壞一張", &good), ("多片", &good), ("掃圖", &good), ("手冊", &good), ("格式", &good), ("點陣", &bmp), ("照片", &jpg)]
        .into_iter().filter(|(a, d)| h.cover(a) != code(d)).map(|x| x.0).collect();
    assert!(bad.is_empty(), "沒有找到：{bad:?}");
    assert_eq!(h.scan(), 0, "沒有變動時不重做");
}

/// 演出者的照片、別張專輯的圖不能拿來用。
#[test]
fn other_peoples_pictures_are_not_covers() {
    let h = Home::new();
    h.put("演出者/folder.png", &png(1));
    h.plain("演出者/專輯", "專輯");
    h.plain("合輯", "合輯");
    h.put("合輯/別張/cover.png", &png(2));
    h.plain("背面", "背面");
    h.put("背面/Scans/back.png", &png(3));
    h.scan();
    assert_eq!((h.cover("專輯"), h.cover("合輯"), h.cover("背面")), (None, None, None));
}

/// 以前找過、沒找到的（舊版的紀錄），更新後要再找一次；程式關著時補上的圖也要發現。
#[test]
fn missing_covers_are_looked_for_again() {
    let h = Home::new();
    for a in ["一", "二", "三", "四"] {
        h.plain(a, a);
    }
    h.scan();
    assert_eq!((h.cover("一"), h.scan()), (None, 0));
    h.put("一/cover.png", &png(1));
    h.scan();
    assert_eq!(h.cover("一"), code(&png(1)), "關著的時候補上的圖");
    // 0.5.0 記下的樣子：只有前三首的路徑與時間
    h.plain("舊", "舊");
    h.put("舊/Scans/front.png", &png(4));
    h.scan();
    let old: String = h.sql().query_row("SELECT cover_sig FROM albums WHERE title='舊'", [], |r| r.get(0)).unwrap();
    h.sql().execute("UPDATE albums SET cover=NULL,cover_sig=? WHERE title='舊'", [old.split('|').next().unwrap()]).unwrap();
    h.scan();
    assert_eq!(h.cover("舊"), code(&png(4)));
    // 開著的時候補上
    h.put("二/BK/front.png", &png(2));
    h.touch("二/BK");
    assert_eq!(h.cover("二"), code(&png(2)));
    h.put("三/cover.gif", &image(image::ImageFormat::Gif, 3));
    h.touch("三/cover.gif");
    assert!(h.cover("三").is_some());
    // 縮圖檔不見了：重做，不會一直是空的
    let one = h.cache.join(format!("{}_s.jpg", h.cover("一").unwrap()));
    fs::remove_file(&one).unwrap();
    h.scan();
    assert!(one.is_file() && h.cover("一").is_some());
    // 磁碟不在的時候不重找，也不改紀錄
    fs::rename(&h.root, h.root.with_extension("off")).unwrap();
    let _ = sync::scan(&h.db, &h.cache, &h.roots(), &Options::default());
    fs::rename(h.root.with_extension("off"), &h.root).unwrap();
    assert_eq!((h.cover("二"), h.cover("四")), (code(&png(2)), None));
}

/// 缺封面的清單說得出原因。
#[test]
fn the_list_says_why() {
    let h = Home::new();
    h.plain("沒圖", "沒圖");
    h.plain("壞圖", "壞圖");
    h.put("壞圖/cover.jpg", b"not an image");
    h.plain("新格式", "新格式");
    h.put("新格式/cover.avif", b"....ftypavif");
    h.scan();
    assert_eq!((h.why("沒圖"), h.why("壞圖"), h.why("新格式")), ("none".into(), "out:bad".into(), "out:avif".into()));
}

/// 資料夾裡明明有圖：副檔名大寫、內嵌的只是網址、放在名稱帶別的字的掃圖資料夾、圖很大，都要找得到。
#[test]
fn pictures_in_the_folder_are_not_missed() {
    let h = Home::new();
    let jpg = image(image::ImageFormat::Jpeg, 1);
    h.plain("大寫", "大寫");
    h.put("大寫/COVER.JPG", &jpg);
    h.plain("曲名", "曲名");
    h.put("曲名/なつのうた!!!! ジャケット.Jpg", &jpg);
    h.plain("網址", "網址");
    (1..=5).for_each(|i| flac(&at(&h.root, &format!("網址/{i}.flac")), "網址", i, Some(b"https://example.com/cover.jpg")));
    h.put("網址/cover.jpg", &jpg);
    for (a, dir) in [("甲", "Scans (PNG)"), ("乙", "BK 600dpi"), ("丙", "Cover & Booklet"), ("丁", "[Scans]"), ("戊", "Artwork_HQ")] {
        h.plain(a, a);
        h.put(&format!("{a}/{dir}/Front.jpg"), &jpg);
    }
    h.plain("大圖", "大圖");
    let mut big = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(6000, 6000, image::Rgb([9, 9, 9])).write_to(&mut big, image::ImageFormat::Png).unwrap();
    h.put("大圖/cover.png", big.get_ref());
    // 名稱只是剛好相同開頭的，不是掃圖
    h.plain("己", "己");
    h.put("己/Artist/Front.jpg", &jpg);
    h.scan();
    let bad: Vec<_> = ["大寫", "曲名", "網址", "甲", "乙", "丙", "丁", "戊", "大圖"].into_iter().filter(|a| h.cover(a).is_none()).collect();
    assert!(bad.is_empty() && h.cover("己").is_none(), "{bad:?}");
}

/// 網路資料夾一時讀不到：不能記成沒有封面，下次要再試。
#[cfg(unix)]
#[test]
fn a_failed_read_is_tried_again() {
    let h = Home::new();
    h.plain("一", "一");
    let away = h.root.with_extension("away");
    std::os::unix::fs::symlink(&away, h.root.join("一/cover.png")).unwrap();
    h.scan();
    assert_eq!(h.cover("一"), None);
    fs::write(&away, png(1)).unwrap();
    h.scan();
    assert_eq!(h.cover("一"), code(&png(1)));
}

fn synch(n: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|s| (n >> s & 127) as u8)
}

fn field(id: &[u8], body: &[u8]) -> Vec<u8> {
    [id, &(body.len() as u32).to_be_bytes(), &[0, 0], body].concat()
}

/// ID3v2.3 標籤。
fn id3(fields: &[Vec<u8>]) -> Vec<u8> {
    let body = fields.concat();
    [&b"ID3\x03\0\0"[..], &synch(body.len()), &body].concat()
}

fn apic(kind: u8, data: &[u8]) -> Vec<u8> {
    field(b"APIC", &[&b"\0image/png\0"[..], &[kind, 0], data].concat())
}

/// 沒有說明區塊外框的 WAV：格式、聲音，後面接 `more`。
fn wav(sound: &[u8], more: &[u8]) -> Vec<u8> {
    let fmt = [&b"fmt \x10\0\0\0\x01\0\x02\0"[..], &44100u32.to_le_bytes(), &176_400u32.to_le_bytes(), &[4, 0, 16, 0]].concat();
    let body = [&b"WAVE"[..], &fmt, b"data", &(sound.len() as u32).to_le_bytes(), sound, more].concat();
    [&b"RIFF"[..], &(body.len() as u32).to_le_bytes(), &body].concat()
}

fn chunk(id: &[u8; 4], d: &[u8]) -> Vec<u8> {
    [&id[..], &(d.len() as u32).to_le_bytes(), d].concat()
}

/// 註解：歌名、演出者、專輯，後面接 `lines`。
fn vorbis(lines: &[Vec<u8>]) -> Vec<u8> {
    let own = ["TITLE", "ARTIST", "ALBUM"].iter().zip(SONG).map(|(k, v)| format!("{k}={v}").into_bytes());
    let lines: Vec<Vec<u8>> = own.chain(lines.iter().cloned()).collect();
    let word = |s: &[u8]| [&(s.len() as u32).to_le_bytes()[..], s].concat();
    [word(b"x"), (lines.len() as u32).to_le_bytes().to_vec(), lines.iter().flat_map(|l| word(l)).collect()].concat()
}

/// 一頁放得下的 Ogg：檔頭一頁、註解一頁。
fn ogg(first: &[u8], second: &[u8]) -> Vec<u8> {
    let page = |flags: u8, no: u32, d: &[u8]| {
        let mut lace = vec![255u8; d.len() / 255];
        lace.push((d.len() % 255) as u8);
        [&b"OggS\0"[..], &[flags], &[0; 8], &1u32.to_le_bytes(), &no.to_le_bytes(), &[0; 4], &[lace.len() as u8], &lace, d].concat()
    };
    [page(2, 0, first), page(4, 1, second)].concat()
}

fn ape_tag(pics: &[(&str, u32, Vec<u8>)]) -> Vec<u8> {
    let own = ["Title", "Artist", "Album"].into_iter().zip(SONG).map(|(k, v)| (k, 0, v.as_bytes().to_vec()));
    let items: Vec<_> = own.chain(pics.iter().cloned()).collect();
    let body: Vec<u8> = items.iter().flat_map(|(k, flags, v)| [&(v.len() as u32).to_le_bytes()[..], &flags.to_le_bytes(), k.as_bytes(), &[0], v].concat()).collect();
    [&body[..], b"APETAGEX", &2000u32.to_le_bytes(), &(body.len() as u32 + 32).to_le_bytes(), &(items.len() as u32).to_le_bytes(), &[0; 12]].concat()
}

fn boxed(name: &[u8; 4], d: &[u8]) -> Vec<u8> {
    [&(d.len() as u32 + 8).to_be_bytes()[..], name, d].concat()
}

/// ID3 的一個文字欄位，UTF-16。
fn words(id: &[u8; 4], s: &str) -> Vec<u8> {
    field(id, &[&[1, 0xff, 0xfe][..], &s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()].concat())
}

/// 每個樣本都寫著這些。
const SONG: [&str; 3] = ["星の歌", "東山奈央", "星たち"];

fn song() -> Vec<u8> {
    [words(b"TIT2", SONG[0]), words(b"TPE1", SONG[1]), words(b"TALB", SONG[2])].concat()
}

/// 各種格式、各種寫法的標籤，每個裡面都有歌名、演出者、專輯與一張圖；標籤或聲音有問題時也要拿得到。
fn cases(good: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let bad = b"\x89PNG\r\n\x1a\nxxxx".to_vec();
    let bare = id3;
    let id3 = |f: &[Vec<u8>]| bare(&[&[song()][..], f].concat());
    let block = [&3u32.to_be_bytes()[..], &9u32.to_be_bytes(), b"image/png", &[0; 20], &(good.len() as u32).to_be_bytes(), good].concat();
    let line = |k: &str, d: &[u8]| format!("{k}={}", STANDARD.encode(d)).into_bytes();
    let (written, old) = (line("METADATA_BLOCK_PICTURE", &block), line("COVERART", good));
    let unpadded = written.iter().copied().filter(|b| *b != b'=').collect::<Vec<_>>();
    let unpadded = [&b"METADATA_BLOCK_PICTURE="[..], &unpadded[22..]].concat();
    let one = id3(&[apic(3, good)]);
    let art = [&b"cover.png\0"[..], good].concat();
    let flat = {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("底.flac");
        flac(&p, "底", 1, None);
        let head = fs::read(p).unwrap()[..42].to_vec();
        let note = vorbis(&[]);
        [&head[..], &[0x84], &(note.len() as u32).to_be_bytes()[1..], &note].concat()
    };
    let data = |d: &[u8]| boxed(b"data", &[&[0, 0, 0, 13, 0, 0, 0, 0][..], d].concat());
    let own: Vec<u8> = [b"\xa9nam", b"\xa9ART", b"\xa9alb"].into_iter().zip(SONG)
        .flat_map(|(k, v)| boxed(k, &boxed(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0][..], v.as_bytes()].concat()))).collect();
    let m4a = |covers: &[u8]| {
        let ilst = boxed(b"ilst", &[&own[..], &boxed(b"covr", covers)].concat());
        [boxed(b"ftyp", b"M4A mp42"), boxed(b"moov", &boxed(b"udta", &boxed(b"meta", &[&[0; 4][..], &ilst].concat())))].concat()
    };
    let meta = |d: &[u8]| boxed(b"meta", &[&[0; 4][..], &boxed(b"ilst", &[&own[..], &boxed(b"covr", &data(d))].concat())].concat());
    let cut = {
        let mut t = one.clone();
        t[6..10].copy_from_slice(&synch(9 << 20));
        t
    };
    vec![
        ("正常.mp3", one.clone()),
        ("其他種類.mp3", id3(&[apic(0, good)])),
        ("封面壞了用下一張.mp3", id3(&[apic(3, &bad), apic(0, good)])),
        ("封面空的.mp3", id3(&[apic(3, b""), apic(0, good)])),
        ("前面多了零.mp3", id3(&[apic(3, &[&[0, 0][..], good].concat())])),
        ("說明結尾寫錯.mp3", id3(&[field(b"APIC", &[&b"\x01image/png\0\x03\0"[..], good].concat())])),
        ("少了格式結尾.mp3", id3(&[field(b"APIC", &[&b"\0image/png\x03\0"[..], good].concat())])),
        ("編碼寫錯.mp3", id3(&[field(b"APIC", &[&b"\x09image/png\0\x03\0"[..], good].concat())])),
        ("說明是別的編碼.mp3", id3(&[field(b"APIC", &[&b"\x03image/png\0\x03\x95\x5c\x8e\x86\0"[..], good].concat())])),
        ("舊名稱.mp3", id3(&[field(b"PIC\0", &[&b"\0PNG\x03\0"[..], good].concat())])),
        ("兩個標籤.mp3", [bare(&[field(b"TIT2", b"\0a")]), one.clone()].concat()),
        ("兩個標籤，前一個沒有文字.mp3", [bare(&[field(b"TSSE", b"\0x")]), one.clone()].concat()),
        ("標籤長度寫錯.mp3", cut),
        ("APE標籤.mp3", [vec![0; 64], ape_tag(&[("Cover Art (Front)", 2, art.clone())])].concat()),
        ("標準.flac", [&flat[..4], &[6], &(block.len() as u32).to_be_bytes()[1..], &block, &flat[4..]].concat()),
        ("前面有標籤.flac", [&one[..], &flat].concat()),
        ("寫在註解.flac", [&flat[..42], &[0x84, 0, 0, 0], &vorbis(std::slice::from_ref(&written))].concat()),
        ("圖長度寫錯.flac", {
            let mut b = block.clone();
            let i = b.len() - good.len() - 4;
            b[i] = 0x40;
            [&flat[..42], &[4], &flat[43..], &[0x86], &(b.len() as u32).to_be_bytes()[1..], &b].concat()
        }),
        ("沃比斯.ogg", ogg(&[&b"\x01vorbis"[..], &[0; 23]].concat(), &[&b"\x03vorbis"[..], &vorbis(std::slice::from_ref(&written)), &[1]].concat())),
        ("沃比斯舊.ogg", ogg(&[&b"\x01vorbis"[..], &[0; 23]].concat(), &[&b"\x03vorbis"[..], &vorbis(&[old]), &[1]].concat())),
        ("歐帕斯.opus", ogg(&[&b"OpusHead\x01"[..], &[0; 10]].concat(), &[&b"OpusTags"[..], &vorbis(&[unpadded])].concat())),
        ("包在奧格.ogg", ogg(&[&b"\x7fFLAC\x01\0\0\x01"[..], &flat[..42]].concat(), &[&[4, 0, 0, 0][..], &vorbis(&[written])].concat())),
        ("猴子.ape", [&b"MAC "[..], &[0; 100], &ape_tag(&[("Cover Art (Front)", 2, art.clone())])].concat()),
        ("波包.wv", [&b"wvpk"[..], &[0; 60], &ape_tag(&[("Cover Art (Other)", 2, art)])].concat()),
        ("小寫.wav", wav(&[1; 8], &chunk(b"id3 ", &one))),
        ("大寫.wav", wav(&[1; 8], &chunk(b"ID3 ", &one))),
        ("單數沒補.wav", wav(&[1; 7], &chunk(b"id3 ", &one))),
        ("外層長度沒更新.wav", {
            let mut w = wav(&[1; 8], &chunk(b"id3 ", &one));
            w[4..8].copy_from_slice(&44u32.to_le_bytes());
            w
        }),
        ("很長的.wav", {
            let w = wav(&[1; 8], &chunk(b"id3 ", &one));
            let ds = chunk(b"ds64", &[&[0; 8][..], &8u64.to_le_bytes(), &[0; 12]].concat());
            let i = w.windows(4).position(|x| x == b"data").unwrap();
            [&b"RF64\xff\xff\xff\xffWAVE"[..], &ds, &w[12..i + 4], &[0xff; 4], &w[i + 8..]].concat()
        }),
        ("標籤在前面.wav", [&one[..], &wav(&[1; 8], b"")].concat()),
        ("標籤在最後.wav", wav(&[1; 8], &one)),
        ("大端.aiff", [&b"FORM\0\0\0\0AIFF"[..], b"id3 ", &(one.len() as u32).to_be_bytes(), &one].concat()),
        ("一張.m4a", m4a(&data(good))),
        ("兩張.m4a", m4a(&[data(&bad), data(good)].concat())),
        ("空的在前.m4a", m4a(&[data(b""), data(good)].concat())),
        ("沒有外層.m4a", [boxed(b"ftyp", b"M4A mp42"), boxed(b"moov", &meta(good))].concat()),
        ("標籤在最外面.m4a", [boxed(b"ftyp", b"M4A mp42"), meta(good)].concat()),
        ("兩個外層.m4a", [boxed(b"ftyp", b"M4A mp42"), boxed(b"moov", &[boxed(b"udta", b""), boxed(b"udta", &meta(good))].concat())].concat()),
        ("結尾有零.m4a", [boxed(b"ftyp", b"M4A mp42"), boxed(b"moov", &boxed(b"udta", &[&meta(good)[..], &[0; 4]].concat()))].concat()),
        ("聲音軌壞了.m4a", [boxed(b"free", b""), boxed(b"ftyp", b"M4A mp42"), boxed(b"moov", &[&b"\0\0\0\x0ctrakbad!"[..], &boxed(b"udta", &meta(good))].concat())].concat()),
        ("中間有空白.wav", wav(&[1; 8], &[&[0; 16][..], &chunk(b"id3 ", &one)].concat())),
        ("聲音長度是零.wav", {
            let mut w = wav(&[1; 8], &chunk(b"id3 ", &one));
            w[40..44].fill(0);
            w
        }),
        ("包在清單裡.wav", wav(&[1; 8], &chunk(b"LIST", &[&b"INFO"[..], &chunk(b"id3 ", &one)].concat()))),
        ("網址寫法.ogg", ogg(&[&b"\x01vorbis"[..], &[0; 23]].concat(), &[&b"\x03vorbis"[..], &vorbis(&[format!("COVERART=data:image/png;base64,{}", STANDARD.encode(good)).into_bytes()]), &[1]].concat())),
        ("標籤在檔尾.mp3", [&[0xffu8, 0xfb, 0, 0].repeat(50)[..], &one].concat()),
        ("前面有雜訊.mp3", [&b"\r\n"[..], &one].concat()),
        ("指錯地方.dsf", [&b"DSD "[..], &28u64.to_le_bytes(), &999u64.to_le_bytes(), &40u64.to_le_bytes(), &[0; 80], &one].concat()),
    ]
}

/// 各種格式、各種寫法的內嵌圖；標籤或聲音有問題時也要拿得到圖。
#[test]
fn embedded_pictures_are_read_in_every_format() {
    let h = Home::new();
    let good = png(1);
    let cases = cases(&good);
    for (name, d) in &cases {
        h.put(&format!("{name}/{name}"), d);
    }
    h.scan();
    let got: std::collections::HashMap<String, Option<String>> = {
        let db = h.sql();
        let mut q = db.prepare("SELECT folder,cover FROM albums WHERE n>0").unwrap();
        q.query_map([], |r| Ok((Path::new(&r.get::<_, String>(0)?).file_name().unwrap().to_string_lossy().into_owned(), r.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    let missed: Vec<_> = cases.iter().filter(|(n, _)| got.get(*n).cloned().flatten() != code(&good)).map(|x| x.0).collect();
    assert!(missed.is_empty(), "沒有讀到：{missed:?}");
}

/// 圖讀得到的寫法，歌名、演出者、專輯也要讀得到。
#[test]
fn names_are_read_wherever_pictures_are() {
    let tmp = tempfile::tempdir().unwrap();
    let mut all: Vec<(String, Vec<u8>)> = cases(&png(1)).into_iter().map(|(n, d)| (n.to_string(), d)).collect();
    // 後面真的有聲音的
    let sound = [&[0xffu8, 0xfb, 0x90, 0][..], &[0; 413]].concat().repeat(8);
    all.extend(all.clone().into_iter().filter(|(n, d)| n.ends_with(".mp3") && d.starts_with(b"ID3")).map(|(n, d)| (format!("有聲音 {n}"), [d, sound.clone()].concat())));
    let missed: Vec<_> = all.into_iter().filter_map(|(name, d)| {
        let p = tmp.path().join(&name);
        fs::write(&p, &d).unwrap();
        let t = rondo_core::tags::read(&p);
        let got = [t["title"].as_str().unwrap(), t["artist"][0].as_str().unwrap_or("沒有"), t["album"].as_str().unwrap_or("沒有")];
        let want = match name.as_str() {
            // 第一個標籤有歌名、聲音也看得懂：原本就讀得到，不去動它
            "有聲音 兩個標籤.mp3" => ["a", "沒有", "沒有"],
            "兩個標籤.mp3" => ["a", SONG[1], SONG[2]],
            _ => SONG,
        };
        assert_eq!(fs::read(&p).unwrap(), d, "{name}");
        (got != want).then(|| format!("{name}：{}", got.join("／")))
    }).collect();
    assert!(missed.is_empty(), "沒有讀到 {} 種：{missed:#?}", missed.len());
}

/// 看不出是什麼編碼的、別首歌的、做壞的，寧可顯示檔名。
#[test]
fn unsure_names_are_not_used() {
    let tmp = tempfile::tempdir().unwrap();
    let title = |d: &[u8], ext: &str| {
        let p = tmp.path().join(format!("檔名.{ext}"));
        fs::write(&p, d).unwrap();
        let t = rondo_core::tags::read(&p);
        assert!(t.get("album").is_none() && t.get("artist").is_none(), "{t}");
        t["title"].as_str().unwrap().to_string()
    };
    let sjis = b"\0\x90\xaf\x82\xcc\x89\xcc";
    let one = |f: Vec<u8>| wav(&[1; 8], &chunk(b"ID3 ", &id3(&[f])));
    assert_eq!(title(&one(field(b"TIT2", b"\0Song")), "wav"), "Song");
    // Shift_JIS 寫成 Latin-1、沒有 BOM 的 UTF-16、不合法的 UTF-8、控制字元
    for bad in [&sjis[..], b"\x01\x66\x26\x30\x6e", b"\x03\x90\xaf\x82", b"\0a\x07b"] {
        assert_eq!(title(&one(field(b"TIT2", bad)), "wav"), "檔名");
    }
    let old = |t: &[u8]| [&b"TAG"[..], t, &vec![0; 125 - t.len()]].concat();
    assert_eq!(title(&[&[0; 64][..], &old(b"Song")].concat(), "mp3"), "Song");
    assert_eq!(title(&[&[0; 64][..], &old(&sjis[1..])].concat(), "mp3"), "檔名");
    // LIST/INFO 常是亂碼，照舊不讀
    assert_eq!(title(&wav(&[1; 8], &chunk(b"LIST", &[&b"INFO"[..], &chunk(b"INAM", b"Song")].concat())), "wav"), "檔名");
    // 好幾首接成一個檔案：後面那首的標籤不是整個檔案的
    let tag = id3(&[words(b"TIT2", "後面那首")]);
    assert_eq!(title(&[&[0; 9000][..], &tag, &[1; 9000]].concat(), "mp3"), "檔名");
    // 欄位比標籤還長：內容已經斷掉
    let mut cut = field(b"TIT2", b"\0Song");
    cut[7] = 200;
    assert_eq!(title(&one(cut), "wav"), "檔名");
    // 中間多了一個位元組，後面的字全部錯開
    let mut odd = words(b"TIT2", "星の歌");
    odd.insert(13, 7);
    assert_eq!(title(&one([odd, words(b"TPE1", "東山奈央")].concat()), "wav"), "檔名");
}

/// 補到的內容不拿來分軌：原本是一首的檔案，不會因為這樣變成好幾首。
#[test]
fn a_sheet_found_loosely_does_not_split_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("整軌.flac");
    let notes = vorbis(&[b"CUESHEET=FILE \"a.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00".to_vec()]);
    // 只有註解、沒有聲音規格的 FLAC：原本整個讀不懂
    fs::write(&p, [&b"fLaC\x84"[..], &(notes.len() as u32).to_be_bytes()[1..], &notes].concat()).unwrap();
    assert_eq!(rondo_core::tags::read(&p)["title"], SONG[0]);
    assert_eq!(rondo_core::tags::sheet(&p), None);
}

/// 隨機弄壞的檔案：不能當掉、也不能停住。
#[test]
fn damaged_tags_are_harmless() {
    let tmp = tempfile::tempdir().unwrap();
    let (all, mut r) = (cases(&png(1)), fastrand::Rng::with_seed(7));
    let t = std::time::Instant::now();
    for i in 0..4000 {
        let (name, mut d) = all[i % all.len()].clone();
        for _ in 0..r.usize(1..6) {
            let at = r.usize(0..d.len());
            match r.usize(0..5) {
                0 => d[at] = r.u8(..),
                1 => d[at..].iter_mut().take(4).for_each(|b| *b = 0xff),
                2 => d.truncate(at.max(1)),
                3 => { d.remove(at); if d.is_empty() { d.push(0) } }
                _ => d.insert(at, r.u8(..)),
            }
        }
        let p = tmp.path().join(name);
        fs::write(&p, &d).unwrap();
        let v = rondo_core::tags::read(&p);
        for s in [v["title"].as_str(), v["album"].as_str(), v["artist"][0].as_str()].into_iter().flatten() {
            assert!(!s.is_empty() && !s.contains('\u{fffd}'), "{name}：{s:?}");
        }
    }
    assert!(t.elapsed().as_secs() < 30, "{:?}", t.elapsed());
}

/// 缺結尾、檢查碼錯的 PNG 補得回來；聲音裡碰巧像圖的幾個位元組不能當成封面。
#[test]
fn nearly_good_pictures_are_used_and_noise_is_not() {
    let h = Home::new();
    let good = png(1);
    let mut sum = good.clone();
    sum[29..33].fill(0);
    for (a, d) in [("少了結尾", &good[..good.len() - 12]), ("檢查碼", &sum)] {
        flac(&at(&h.root, &format!("{a}/1.flac")), a, 1, Some(d));
    }
    let fake = [&[0u8; 500][..], b"\xff\xd8\xff\xe0\0\x10JFIF\0", &[7; 900], b"\x89PNG\r\n\x1a\n", &[9; 900]].concat();
    h.put("聲音/a.wav", &wav(&fake, b""));
    h.scan();
    assert!(h.cover("少了結尾").is_some() && h.cover("檢查碼").is_some());
    let none: i64 = h.sql().query_row("SELECT count(*) FROM albums WHERE cover IS NULL AND cover_sig LIKE '%|none'", [], |r| r.get(0)).unwrap();
    assert_eq!(none, 1);
}

/// 有內嵌圖但用不了時，清單說得出停在哪一步。
#[test]
fn the_list_says_what_is_wrong_inside() {
    let h = Home::new();
    let cases: [(&str, &[u8], &str); 6] = [
        ("壞的", b"\x89PNG\r\n\x1a\nxxxx", "in:png"),
        ("新的", b"\0\0\0\x1cftypavif\0\0\0\0", "in:avif"),
        ("印刷", b"II*\0\x08\0\0\0", "in:tiff"),
        ("網址", b"https://example.com/a.jpg", "in:link"),
        ("亂的", b"nothing here", "in:bad"),
        ("空的", b"", "none"),
    ];
    for (a, d, _) in &cases {
        (1..=2).for_each(|i| flac(&at(&h.root, &format!("{a}/{i}.flac")), a, i, Some(d)));
    }
    // 標籤在圖的前面就斷掉
    h.plain("斷掉", "斷掉");
    let whole = fs::read(at(&h.root, "斷掉/1.flac")).unwrap();
    fs::write(at(&h.root, "斷掉/1.flac"), [&whole[..whole.len() - 3], &[]].concat()).unwrap();
    h.scan();
    let got: Vec<String> = cases.iter().map(|c| h.why(c.0)).collect();
    assert_eq!(got, cases.map(|c| c.2.to_string()));
    let db = h.sql();
    let all: Vec<String> = db.prepare("SELECT cover_sig FROM albums WHERE cover IS NULL AND n>0 AND folder LIKE '%斷掉'").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(all.iter().any(|s| s.ends_with("|tag")), "{all:?}");
    assert_eq!(h.scan(), 0, "知道原因的不會每次重找");
}

/// 做壞的檔案不能卡住或吃光記憶體。
#[test]
fn hostile_pictures_are_harmless() {
    let h = Home::new();
    let huge = |d: &[u8]| [&d[..4], &[0xff; 4], &d[8..]].concat();
    let t = id3(&[apic(3, &png(1))]);
    let mut seed = 7u32;
    let mut noise = |n: usize| -> Vec<u8> {
        (0..n).map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as u8
        }).collect()
    };
    let heads: [(&str, &[u8]); 8] = [("mp3", b"ID3\x03\0\0\0\x7f\x7f\x7fAPIC"), ("flac", b"fLaC\x06\xff\xff\xff\0\0\0\x03\xff\xff\xff\xff"), ("ogg", b"OggS\0\x02"), ("wav", b"RIFF\xff\xff\xff\xffWAVEid3 \xff\xff\xff\xff"),
        ("aiff", b"FORM\xff\xff\xff\xffAIFFID3 \xff\xff\xff\xff"), ("dff", b"FRM8\xff\xff\xff\xff\xff\xff\xff\xffDSD ID3 \xff\xff\xff\xff\xff\xff\xff\xff"), ("m4a", b"\0\0\0\x08ftyp\0\0\0\x01moov\xff\xff\xff\xff\xff\xff\xff\xff"), ("ape", b"APETAGEX\0\0\0\0\xff\xff\xff\xff\xff\xff\xff\xff")];
    for (ext, head) in heads {
        for i in 0..20 {
            h.put(&format!("{ext}{i}/a.{ext}"), &[head, &noise(i * 97)].concat());
        }
    }
    h.put("長/a.mp3", &huge(&t));
    // 沒有內容的 1 GB 檔案
    h.put("空/a.wav", b"RIFF\0\0\0\0WAVE");
    fs::OpenOptions::new().write(true).open(at(&h.root, "空/a.wav")).unwrap().set_len(1 << 30).unwrap();
    let t = std::time::Instant::now();
    h.scan();
    assert!(t.elapsed().as_secs() < 30, "{:?}", t.elapsed());
}
