//! 沒有標明編碼的舊文字：CUE 與 MP3 的標籤照原本的編碼解開；本來就看得懂的一個字都不能變。
mod common;
use common::{id3, id3v1, lossless, mp3};
use encoding_rs::{Encoding, BIG5, EUC_JP, EUC_KR, GBK, SHIFT_JIS, UTF_8, WINDOWS_1252};
use rondo_core::{library as lib, sync, tags};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

type Disc = (&'static str, &'static str, &'static [&'static str]);

/// 每一種編碼幾張不同的專輯：專輯、演出者、歌名。
fn discs() -> Vec<(&'static Encoding, Disc)> {
    vec![
        (BIG5, ("八度空間", "周杰倫", &["半獸人", "半島鐵盒", "暗號", "火車叨位去", "爺爺泡的茶"])),
        (BIG5, ("落雨聲", "江蕙", &["落雨聲", "家後", "惜別的海岸", "風中的蠟燭"])),
        (BIG5, ("蕭邦 夜曲全集", "魯賓斯坦", &["降E大調夜曲 作品9之2", "離別曲", "雨滴前奏曲"])),
        (GBK, ("那一年", "许巍", &["故乡", "闪亮的瞬间", "水妖", "我思念的城市"])),
        (GBK, ("怀旧金曲", "群星", &["涛声依旧", "弯弯的月亮", "千万次的问", "好汉歌"])),
        (GBK, ("千と千尋の神隠し", "久石譲", &["あの夏へ", "竜の少年", "帰る日"])),
        (EUC_KR, ("다시 부르기", "김광석", &["서른 즈음에", "이등병의 편지", "사랑했지만"])),
        (EUC_JP, ("残酷な天使のテーゼ", "高橋洋子", &["残酷な天使のテーゼ", "魂のルフラン", "心よ原始に戻れ"])),
        (WINDOWS_1252, ("Ágætis byrjun", "Sigur Rós", &["Svefn-g-englar", "Starálfur", "Ný batterí", "Viðrar vel til loftárása"])),
        (WINDOWS_1252, ("Die Zauberflöte", "Wolfgang Amadeus Mozart", &["Ouvertüre", "Der Hölle Rache", "Bei Männern, welche Liebe fühlen"])),
        // 原本就對的
        (SHIFT_JIS, ("カードキャプターさくら", "坂本真綾", &["プラチナ", "夜の歌", "ヒトリジメ"])),
        (SHIFT_JIS, ("ｶﾗｵｹ全集", "ｻｻﾞﾝ", &["ﾁｬｺの海岸物語", "ｴﾘｰ", "ﾐｽ･ﾌﾞﾗﾝﾆｭｰ･ﾃﾞｲ"])),
        (SHIFT_JIS, ("Greatest Hits", "TM NETWORK", &["Get Wild", "Self Control (方舟に曳かれて)", "Still Love Her"])),
        (SHIFT_JIS, ("ＢＥＳＴ", "ＴＭ　ＮＥＴＷＯＲＫ", &["ＬＯＶＥ　ＴＲＡＩＮ", "ＲＡＩＮＢＯＷ", "１９７４", "ＤＲＡＧＯＮ"])),
        // 日本的檔案也有整份俄文、希臘文的
        (SHIFT_JIS, ("КАТЮША", "КРАСНЫЙ ХОР", &["КАЛИНКА", "ТРОЙКА", "ЖУРАВЛИ", "Подмосковные вечера"])),
        (SHIFT_JIS, ("ΟΥΡΑΝΟΣ", "ΧΟΡΟΣ", &["ΑΝΕΜΟΣ", "ΘΑΛΑΣΣΑ", "ΣΕΛΗΝΗ"])),
    ]
}

fn encode(e: &'static Encoding, s: &str) -> Vec<u8> {
    let (b, _, bad) = e.encode(s);
    assert!(!bad, "{} 沒有「{s}」", e.name());
    b.into_owned()
}

fn sheet((album, artist, songs): Disc) -> String {
    let mut t = format!("REM DATE 2004\r\nPERFORMER \"{artist}\"\r\nTITLE \"{album}\"\r\nFILE \"CDImage.wav\" WAVE\r\n");
    for (i, x) in songs.iter().enumerate() {
        t += &format!("  TRACK {:02} AUDIO\r\n    TITLE \"{x}\"\r\n    INDEX 01 00:{:02}:00\r\n", i + 1, i * 3);
    }
    t
}

fn scan(root: &Path, data: &Path) -> Vec<(String, Value)> {
    fs::create_dir_all(data.join("covers")).unwrap();
    sync::scan(&data.join("l.db"), &data.join("covers"), &[root.to_str().unwrap().into()], &sync::Options::default()).unwrap();
    let db = lib::connect(&data.join("l.db")).unwrap();
    let mut q = db.prepare("SELECT path,tags FROM files ORDER BY path").unwrap();
    q.query_map([], |r| Ok((r.get(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap()))).unwrap().map(Result::unwrap).collect()
}

/// 不管是哪一種編碼，整軌的歌名、演出者、專輯都要對。
#[test]
fn sheets() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("音樂");
    let list = discs();
    for (i, (e, d)) in list.iter().enumerate() {
        let dir = root.join(format!("{i:02}"));
        common::wav(&dir.join("CDImage.wav"), 20.0, i as u8, &[]);
        fs::write(dir.join("a.cue"), encode(e, &sheet(*d))).unwrap();
    }
    // 沒有 BOM 的 UTF-16
    for (n, big) in [("98", false), ("99", true)] {
        let b: Vec<u8> = sheet(list[0].1).encode_utf16().flat_map(|u| if big { u.to_be_bytes() } else { u.to_le_bytes() }).collect();
        common::wav(&root.join(n).join("CDImage.wav"), 20.0, 99, &[]);
        fs::write(root.join(n).join("a.cue"), b).unwrap();
    }
    let got = scan(&root, tmp.path());
    let mut wrong = Vec::new();
    for (n, name, (album, artist, songs)) in list.iter().enumerate().map(|(i, x)| (format!("{i:02}"), x.0.name(), x.1)).chain([("98".into(), "UTF-16LE", list[0].1), ("99".into(), "UTF-16BE", list[0].1)]) {
        let dir = root.join(&n).to_str().unwrap().to_string();
        let mine: Vec<&Value> = got.iter().filter(|x| x.0.starts_with(&dir)).map(|x| &x.1).collect();
        let want: Vec<_> = songs.iter().map(|s| (json!(s), json!([artist]), json!(album))).collect();
        let have: Vec<_> = mine.iter().map(|t| (t["title"].clone(), t["artist"].clone(), t["album"].clone())).collect();
        if want != have {
            wrong.push(format!("{name}：要 {album}／{}，得 {}／{}", songs[0], have[0].2, have[0].0));
        }
    }
    assert!(wrong.is_empty(), "{} 張不對：\n{}", wrong.len(), wrong.join("\n"));
}

/// 寫成 Latin-1 的標籤（ID3v2 的編碼 0、ID3v1）其實是別的編碼。
#[test]
fn tags_marked_as_latin1() {
    let tmp = tempfile::tempdir().unwrap();
    let mut wrong = Vec::new();
    for (e, (album, artist, songs)) in discs().into_iter().chain([(UTF_8, ("七里香", "周杰倫", &["藉口", "外婆"] as &[&str])), (UTF_8, ("Ágætis byrjun", "Sigur Rós", &["Starálfur", "Ný batterí"])), (UTF_8, ("Crush", "Bon Jovi", &["It’s My Life"]))]) {
        for (n, title) in songs.iter().enumerate() {
            let b = [title, artist, album].map(|s| encode(e, s));
            let v2 = mp3(&id3(0, &[("title", b[0].clone()), ("artist", b[1].clone()), ("album", b[2].clone())]), b"");
            let v1 = mp3(b"", &id3v1([&b[0], &b[1], &b[2]]));
            for (kind, d) in [("v2", v2), ("v1", v1)] {
                let p = tmp.path().join(format!("{n}.mp3"));
                fs::write(&p, d).unwrap();
                let t = tags::read(&p);
                assert_eq!(t["ok"], true);
                let have = [&t["title"], &t["artist"][0], &t["album"]].map(|v| v.as_str().unwrap_or_default().to_string());
                // 三十個位元組放不下的，留下放得下的整個字
                let want = [title, artist, album];
                let same = have.iter().zip(want).all(|(h, w)| h == w || kind == "v1" && !h.is_empty() && w.starts_with(h.as_str()) && encode(e, w).len() > 30 && encode(e, h).len() >= 26);
                if !same {
                    wrong.push(format!("{} {kind}：要 {want:?}，得 {have:?}", e.name()));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} 首不對：\n{}", wrong.len(), wrong.join("\n"));
}

/// 真的是西歐文字的，照標準讀，一個字都不能變成中日文；只多了 Windows 才有的引號與破折號。
#[test]
fn western_names_stay() {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["Déjà Vu", "Für Elise", "Ágætis byrjun", "It’s My Life", "Señorita", "¿Quién me ha robado el mes de abril?", "¡Ay, Carmela!", "Coração Vagabundo", "Canções", "Grüße", "Häät", "Åäö", "Créée", "Été", "Óð", "À toi", "Ça", "Ý",
                 "Björk", "Édith Piaf", "“Heroes”", "Rock ’n’ Roll", "Œuvre complète", "Mötley Crüe", "Motörhead", "Sinéad O’Connor", "19 días y 500 noches", "Það sést ekki sætari mey", "Yötön yö", "Så længe jeg lever", "¥ € $", "°C-ute", "½", "²", "«Là-bas»", "Má vlast: Šárka", "Šárka", "Ça ira", "Öö", "360°"] {
        for d in [mp3(&id3(0, &[("title", encode(WINDOWS_1252, name))]), b""), mp3(b"", &id3v1([&encode(WINDOWS_1252, name), b"", b""])),
                  mp3(&id3(0, &[("title", encode(WINDOWS_1252, name)), ("artist", b"Various Artists".to_vec()), ("album", b"Best".to_vec())]), b""),
                  mp3(&id3(0, &[("title", encode(WINDOWS_1252, name)), ("artist", encode(WINDOWS_1252, "Ça plane pour moi")), ("album", encode(WINDOWS_1252, "Šátek"))]), b"")] {
            let p = tmp.path().join("a.mp3");
            fs::write(&p, d).unwrap();
            let t = tags::read(&p)["title"].as_str().unwrap().to_string();
            // ID3v1 只放得下三十個字
            assert!(t == name || t == name.chars().take(30).collect::<String>().trim(), "{name} → {t}");
        }
    }
}

fn ape(items: &[(&str, &str)]) -> Vec<u8> {
    let body: Vec<u8> = items.iter().flat_map(|(k, v)| [&(v.len() as u32).to_le_bytes()[..], &[0; 4], k.as_bytes(), &[0], v.as_bytes()].concat()).collect();
    [&body[..], b"APETAGEX", &2000u32.to_le_bytes(), &(body.len() as u32 + 32).to_le_bytes(), &(items.len() as u32).to_le_bytes(), &[0; 12]].concat()
}

/// APE 標籤與 ID3v1 都有時，每一欄以 APE 為準；ID3v2 有寫的還是它優先。
#[test]
fn ape_before_id3v1() {
    let tmp = tempfile::tempdir().unwrap();
    let read = |d: Vec<u8>| {
        let p = tmp.path().join("檔名.mp3");
        fs::write(&p, d).unwrap();
        tags::read(&p)
    };
    let long = "The Phantom of the Opera (Original Cast)";
    let v1 = |t: &str, a: &str, l: &str| id3v1([&encode(BIG5, t), &encode(BIG5, a), &encode(BIG5, l)]);
    let t = read(mp3(b"", &[ape(&[("Title", long), ("Artist", "周杰倫"), ("Album Artist", "群星"), ("Track", "7/12"), ("Disc", "2"), ("Year", "2008")]), v1(long, "別人", "魔杰座")].concat()));
    assert_eq!((&t["title"], &t["artist"], &t["album"], &t["albumartist"]), (&json!(long), &json!(["周杰倫"]), &json!("魔杰座"), &json!(["群星"])));
    assert_eq!((&t["track"], &t["disc"], &t["year"]), (&json!(7), &json!(2), &json!(2008)));
    // ID3v2 有歌名與演出者：只有原本從 ID3v1 來的專輯改看 APE，其他的不多不少
    let head = id3(3, &[("title", "稻香".into()), ("artist", "周杰倫".into())]);
    let t = read(mp3(&head, &[ape(&[("Title", "別的"), ("Album", "魔杰座"), ("Composer", "某人"), ("Year", "1999")]), v1("稻", "周", "魔杰")].concat()));
    assert_eq!((&t["title"], &t["artist"], &t["album"], &t["year"], t.get("composer")), (&json!("稻香"), &json!(["周杰倫"]), &json!("魔杰座"), &json!(1999), None));
    // 只有音量的 APE（MP3Gain）：名稱照舊看 ID3v1
    let t = read(mp3(b"", &[ape(&[("MP3GAIN_MINMAX", "100,200")]), v1("稻香", "周杰倫", "魔杰座")].concat()));
    assert_eq!((&t["title"], &t["artist"], &t["album"]), (&json!("稻香"), &json!(["周杰倫"]), &json!("魔杰座")));
    // 寫壞的 APE 不影響其他的
    let mut bad = ape(&[("Title", "稻香")]);
    let at = bad.len() - 20;
    bad[at..at + 4].fill(0xff);
    let t = read(mp3(b"", &[bad, v1("稻香", "周杰倫", "魔杰座")].concat()));
    assert_eq!((&t["ok"], &t["title"]), (&json!(true), &json!("稻香")));
}

/// APE、WavPack 的標籤有一項不是 UTF-8 時，只少那一項：其他的欄位、長度、取樣率和沒有那一項的檔案完全相同。
#[test]
fn one_bad_item() {
    let tmp = tempfile::tempdir().unwrap();
    for ext in ["wv", "ape"] {
        let p = tmp.path().join(format!("05 檔名.{ext}"));
        let read = |items: &[(&str, &[u8])]| {
            fs::write(&p, lossless(ext, 200, items)).unwrap();
            tags::read(&p)
        };
        let good: [(&str, &[u8]); 5] = [("Title", "一".as_bytes()), ("Artist", "東山奈央".as_bytes()), ("Album", "彩色".as_bytes()), ("Track", b"5"), ("Year", b"2018")];
        let want = read(&good);
        assert_eq!((&want["ok"], &want["dur"], &want["rate"], &want["bits"], &want["title"]), (&json!(true), &json!(200.0), &json!(44100), &json!(16), &json!("一")), "{ext}");
        // 切在字中間的、舊編碼的、圖標成文字的
        let (cut, old, name) = ("壞掉的註解".as_bytes(), encode(BIG5, "註解"), encode(SHIFT_JIS, "歌名"));
        for bad in [("Comment", &cut[..14]), ("Comment", &old), ("Cover Art (Front)", b"a.jpg\0\xff\xd8\xff\xe0\0\x10JFIF"), ("Title", &name)] {
            for at in [0, good.len()] {
                let mut items = good.to_vec();
                items.insert(at, bad);
                assert_eq!(read(&items), want, "{ext}：第 {at} 項是壞的 {}", bad.0);
            }
        }
        // 壞的就是歌名：和沒有寫一樣，用檔名。規格是 UTF-8，不猜是哪一種編碼
        let t = read(&[("Title", &name), good[1], good[2]]);
        assert_eq!((&t["ok"], &t["dur"], &t["title"], &t["track"], &t["artist"], &t["album"]), (&json!(true), &json!(200.0), &json!("檔名"), &json!(5), &json!(["東山奈央"]), &json!("彩色")), "{ext}");
        // 名稱不合規定的照舊整個不收；訊息要分得出來，不然每次掃描都會再讀
        let mut b = lossless(ext, 200, &[good[0], ("Comment", b"")]);
        let at = b.windows(7).position(|w| w == b"Comment").unwrap();
        b[at] = 0xff;
        fs::write(&p, b).unwrap();
        let t = tags::read(&p);
        assert!(t["ok"] == false && t["title"] == "一" && !t["err"].as_str().unwrap().contains("utf-8"), "{t}");
    }
}

/// 歌旁邊放一個歌詞檔，讀到什麼。
fn beside(song: &Path, b: &[u8]) -> Option<String> {
    fs::write(song.with_extension("lrc"), b).unwrap();
    tags::lyrics(song)
}

/// 歌詞檔不管是哪一種編碼、只有幾行，都照原來的字；本來就對的 Shift_JIS、UTF-8、UTF-16 一個字都不變。
#[test]
fn lyric_files() {
    let tmp = tempfile::tempdir().unwrap();
    let song = tmp.path().join("歌.flac");
    fs::write(&song, b"").unwrap();
    let mut wrong = Vec::new();
    for (e, (album, artist, songs)) in discs() {
        // 用歌名代替歌詞
        let lines: Vec<String> = songs.iter().enumerate().map(|(i, x)| format!("[00:{:02}.50]{x}\r\n", i * 4)).collect();
        for t in [format!("[ti:{album}]\r\n[ar:{artist}]\r\n{}", lines.concat()), lines.concat(), songs[..2].join("\n")] {
            let wide = |le: bool| t.encode_utf16().flat_map(|u| if le { u.to_le_bytes() } else { u.to_be_bytes() }).collect::<Vec<_>>();
            for (name, b) in [(e.name(), encode(e, &t)), ("UTF-8", t.clone().into_bytes()), ("UTF-8 BOM", [b"\xef\xbb\xbf", t.as_bytes()].concat()),
                              ("UTF-16LE BOM", [&b"\xff\xfe"[..], &wide(true)].concat()), ("UTF-16BE BOM", [&b"\xfe\xff"[..], &wide(false)].concat())] {
                let got = beside(&song, &b);
                if got.as_ref() != Some(&t) {
                    wrong.push(format!("{name}：{t:?}\n     → {got:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} 個不對：\n{}", wrong.len(), wrong.join("\n"));
    // 少了一個位元組：只有那一個字看不懂，其他的照樣是 UTF-8
    let mut b = "[00:01.00]半島鐵盒\n[00:05.00]火車叨位去\n[00:09.00]爺爺泡的茶\n".as_bytes().to_vec();
    b.remove(12);
    let t = beside(&song, &b).unwrap();
    assert!(t.contains("島鐵盒\n[00:05.00]火車叨位去\n[00:09.00]爺爺泡的茶"), "{t}");
}

/// 哪一種都不像的歌詞檔當作沒有：不顯示亂碼，改用音檔裡的；音檔裡也沒有就是沒有。
#[test]
fn unreadable_lyric_files() {
    let tmp = tempfile::tempdir().unwrap();
    let song = tmp.path().join("歌.wv");
    let sound = |tag: &[u8]| fs::write(&song, [&b"wvpk"[..], &[0; 60], tag].concat()).unwrap();
    let words = "[00:01.00]Первая строка песни\r\n[00:05.00]Вторая строка песни\r\n[00:09.00]Третья строка\r\n";
    let noise: Vec<u8> = (1..2000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    for (name, b) in [("俄文", encode(encoding_rs::WINDOWS_1251, words)), ("圖片", [&b"\xff\xd8\xff\xe0\0\x10JFIF\0"[..], &noise].concat())] {
        sound(b"");
        assert_eq!(beside(&song, &b), None, "{name}");
        sound(&ape(&[("Lyrics", "[00:01.00]音檔裡的歌詞")]));
        assert_eq!(beside(&song, &b).as_deref(), Some("[00:01.00]音檔裡的歌詞"), "{name}");
    }
}
