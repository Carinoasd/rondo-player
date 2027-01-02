//! 讀單一音檔的 tag、音訊規格與封面。只讀不寫。
//! 結果與 `rondo/tags.py` 相同；解析規則對照該版使用的 mutagen。
mod adts;
mod asf;
mod chunks;
mod genres;
mod id3;
mod loose;
mod mkv;
mod mp3;
mod mp4;
mod mpc;
mod other;
mod pics;
mod reader;
mod sound;
mod tak;
mod tta;
mod vorbis;

pub(crate) use sound::{sound, Codec, Sound};
use crate::text::{digits, round2, strip, S};
use reader::{unread, Src, R, UNREADABLE};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::LazyLock;

pub const EXTS: &[&str] = &["flac", "wav", "dsf", "dff", "m4a", "mp3", "ogg", "opus", "aif", "aiff", "ape", "wv", "tak", "tta", "wma", "mpc", "aac", "mka", "iso"];

/// 後來加的六種，說明在 `docs/FORMATS.md`。只有副檔名是這幾種時才用新的讀法：
/// 原本的十二種怎麼認、讀到什麼，一個字都不變，存著的紀錄才對得上。
const NEW: [&str; 6] = ["tak", "tta", "wma", "mpc", "aac", "mka"];

/// 後來加的格式不能交給播放核心的理由，掃描時記在 `files.tags` 的 `err`。電腦要播之前看紀錄就知道，不必等硬碟。
/// 「不支援這種檔案」「檔案不完整」也算：有的檔頭會碰到播放核心還沒修的弱點，見 `asf.rs`。
pub(crate) const REASONS: [&str; 15] = [asf::LOCKED, asf::ODD, asf::CUT, mkv::SECRET, mkv::FOREIGN, mkv::SILENT, mpc::OLD, mpc::ODD, tak::OLD, tak::RARE, tta::TWO, tta::SECRET, tta::FLOAT, tta::WIDE, tta::RARE];

pub(crate) fn newer(ext: &str) -> bool {
    NEW.contains(&ext)
}

/// SQL 的條件：曲目 `t` 放不出來（版權鎖、要密碼、太舊、看不懂）。只有後來加的格式會這樣，先看副檔名就不必每首都查。
pub(crate) const BARRED: &str = "(t.ext IN ('tak','tta','wma','mpc','aac','mka') AND EXISTS(SELECT 1 FROM files f WHERE f.id=t.id AND CASE WHEN json_valid(f.tags) THEN json_extract(f.tags,'$.ok')=0 END))";

/// 一種後來加的格式。`at` 都是聲音開始的地方，前面的 ID3 已經跳過。
struct Kind {
    /// 內容是不是這一種，副檔名寫什麼不算數。第三個參數是開頭的 16 個位元組，可能不夠長
    is: fn(&mut Src, u64, &[u8]) -> R<bool>,
    read: fn(&mut Src, u64) -> R<Parsed>,
    sound: fn(&mut Src, u64) -> R<Sound>,
    /// 解不開的理由：版權鎖、要密碼、太舊
    locked: fn(&mut Src, u64) -> R<Option<&'static str>>,
}

const KINDS: [Kind; 6] = [
    Kind { is: tak::is, read: tak::read, sound: tak::sound, locked: tak::locked },
    Kind { is: tta::is, read: tta::read, sound: tta::sound, locked: tta::locked },
    Kind { is: mpc::is, read: mpc::read, sound: mpc::sound, locked: mpc::locked },
    Kind { is: asf::is, read: asf::read, sound: asf::sound, locked: asf::locked },
    Kind { is: mkv::is, read: mkv::read, sound: mkv::sound, locked: mkv::locked },
    Kind { is: adts::is, read: adts::read, sound: adts::sound, locked: adts::locked },
];

/// 前面疊著的 ID3v2 到哪裡為止。要和播放核心算的一樣：差一點點，我們認不出是哪一種，它卻認得。
fn after_id3(src: &mut Src) -> R<u64> {
    let mut at = 0;
    for _ in 0..=16 {
        let h = src.at(at, 10)?;
        if !h.starts_with(b"ID3") || h.len() < 10 || h[3] == 0xff || h[4] == 0xff || h[6..].iter().any(|b| b & 0x80 != 0) {
            return Ok(at);
        }
        // 後面可以再有十個位元組的結尾
        at += 10 + u64::from(id3::padded(&h[6..])) + if h[5] & 0x10 != 0 { 10 } else { 0 };
    }
    Err("前面的標籤太多".into())
}

/// 看內容是哪一種後來加的格式，以及聲音從哪裡開始。
fn fresh(src: &mut Src) -> R<Option<(&'static Kind, u64)>> {
    let at = after_id3(src)?;
    let h = src.at(at, 16)?;
    for k in &KINDS {
        if (k.is)(src, at, &h)? {
            return Ok(Some((k, at)));
        }
    }
    Ok(None)
}

/// 要播、要轉檔之前先問：聲音從第幾個位元組開始，或是解不開的理由（有版權鎖、要密碼、太舊）。
/// 解不開的交給 mpv 會先放出一小段雜音；前面多了 ID3v2 的，新的 FFmpeg 大多認不出來，要跳過才放得出聲音。
/// 只看後來加的格式；其他的、讀不到的都是 0，由 mpv 自己說。我們看不懂的不交出去：它可能認得，裡面有版權鎖就漏過去了。
pub(crate) fn opened(path: &Path) -> Result<u64, &'static str> {
    let ext = ext(&path.file_name().unwrap_or_default().to_string_lossy());
    if !newer(&ext) {
        return Ok(0);
    }
    let seen = guarded(|| {
        let mut src = Src::open(path).map_err(unread)?;
        Ok(match fresh(&mut src)? {
            Some((k, at)) => (k.locked)(&mut src, at)?.map_or(Ok(at), Err),
            // 是原本的格式，只是副檔名改過
            None => parse(path, &ext, |_| ()).map(|_| Ok(0))?,
        })
    });
    match seen {
        Err(e) if !e.starts_with(UNREADABLE) => Err(asf::ODD),
        r => r.unwrap_or(Ok(0)),
    }
}

/// 播放核心說放不出來時才問：聲音從第幾個位元組開始，前面疊著 ID3v2 的才不是 0。
/// 後來加的格式再看一次能不能交出去：掃描之後檔案可能換過。
pub(crate) fn front(path: &Path) -> Result<u64, &'static str> {
    if newer(&ext(&path.file_name().unwrap_or_default().to_string_lossy())) {
        return opened(path);
    }
    Ok(guarded(|| {
        let mut src = Src::open(path).map_err(unread)?;
        Ok(after_id3(&mut src)?).map(|at| if at < src.len { at } else { 0 })
    }).unwrap_or(0))
}

/// 解不開的理由，見 `opened`。
pub(crate) fn locked(path: &Path) -> Option<&'static str> {
    opened(path).err()
}

/// TAK 要從第 `secs` 秒開始時，前面可以跳過多少，見 `leap.rs`。看不懂、省不到 `least` 個位元組、讀不到的都是 None。
pub(crate) fn skip(path: &Path, secs: f64, least: u64) -> Option<tak::Skip> {
    guarded(|| {
        let mut src = Src::open(path).map_err(unread)?;
        let Some((_, at)) = fresh(&mut src)? else { return Ok(None) };
        tak::skip(&mut src, at, secs, least)
    }).ok()?
}

type Raw = HashMap<&'static str, Vec<String>>;

/// 一個音檔裡讀出來的東西。
#[derive(Default)]
struct Parsed {
    raw: Raw,
    dur: f64,
    rate: i64,
    bits: i64,
    /// 聲音看不懂，文字是用寬鬆的方法讀到的
    err: Option<String>,
}

/// `._歌名.flac`：Mac 放在外接碟、網路磁碟上的附帶資料，不是真的檔案。
pub(crate) fn beside(path: &str) -> bool {
    path.rsplit(MAIN_SEPARATOR).next().is_some_and(|n| n.starts_with("._"))
}

/// 小寫的副檔名，規則同 `os.path.splitext`。
/// Mac 的附帶資料當成沒有副檔名。
pub fn ext(name: &str) -> String {
    if beside(name) {
        return String::new();
    }
    name.trim_start_matches('.').rsplit_once('.').map(|x| x.1.to_lowercase()).unwrap_or_default()
}

/// 標籤是 ID3 的格式。
pub(crate) fn has_id3(name: &str) -> bool {
    ["mp3", "wav", "aif", "aiff", "dsf", "dff"].contains(&ext(name).as_str())
}

fn has(data: &[u8], pat: &[u8]) -> bool {
    data.windows(pat.len()).any(|w| w == pat)
}

/// 依開頭內容與副檔名判斷格式。都不像時回傳 None（不算壞檔，只是沒有 tag）。
fn parse(path: &Path, ext: &str, set: impl FnOnce(&mut Src)) -> R<Option<Parsed>> {
    let mut src = Src::open(path).map_err(unread)?;
    set(&mut src);
    if NEW.contains(&ext) {
        if let Some((k, at)) = fresh(&mut src)? {
            return (k.read)(&mut src, at).map(Some);
        }
    }
    let h = src.at(0, 128)?;
    let starts = |p: &[u8]| h.starts_with(p) as i32;
    let is = |e: &str| (ext == e) as i32;
    let ogg = |p: &[u8]| (h.starts_with(b"OggS") && has(&h, p)) as i32;
    type Load = fn(&mut Src) -> R<Parsed>;
    let mpeg = [&b"ID3"[..], b"\xff\xf2", b"\xff\xf3", b"\xff\xfa", b"\xff\xfb"].iter().any(|p| h.starts_with(p));
    // 同分時名稱排後面的優先
    let kinds: [(i32, &str, Load); 11] = [
        (starts(b"FORM") * 2 + is("aif") + is("aiff"), "AIFF", chunks::aiff),
        (starts(b"FRM8") * 2 + is("dff"), "DSDIFF", chunks::dff),
        (starts(b"DSD ") * 2 + is("dsf"), "DSF", chunks::dsf),
        (starts(b"fLaC") + is("flac") * 3, "FLAC", vorbis::flac),
        (mpeg as i32 * 2 + is("mp3"), "MP3", mp3::mp3),
        (has(&h, b"ftyp") as i32 + has(&h, b"mp4") as i32, "MP4", mp4::mp4),
        (starts(b"MAC ") + is("ape"), "MonkeysAudio", other::ape),
        (ogg(b"fLaC") + ogg(b"FLAC"), "OggFLAC", vorbis::ogg_flac),
        (ogg(b"OpusHead"), "OggOpus", vorbis::ogg_opus),
        (ogg(b"\x01vorbis"), "OggVorbis", vorbis::ogg_vorbis),
        (starts(b"RIFF") + (h.get(8..12) == Some(b"WAVE")) as i32 + is("wav"), "WAVE", chunks::wav),
    ];
    let best = kinds.iter().max_by_key(|k| (k.0, k.1)).expect("有格式");
    if h.starts_with(b"wvpk") && best.0 <= 2 {
        return other::wavpack(&mut src).map(Some);
    }
    if best.0 > 0 {
        return best.2(&mut src).map(Some);
    }
    if NEW.contains(&ext) {
        return Err("認不出這個檔案的格式".into());
    }
    other::tag_only(&mut src)
}

fn clean(values: &[String]) -> Vec<String> {
    values.iter().filter_map(|v| {
        let v = v.replace('\u{feff}', "");
        let v = strip(strip(&v).trim_matches('\0'));
        (!v.is_empty() && !v.contains('\u{fffd}')).then(|| v.to_string())
    }).collect()
}

/// 一個欄位合計最多 64 KB，放不下的值不要。整筆超過資料庫一格的上限時，一個壞檔會讓整次掃描失敗。
fn fit(mut values: Vec<String>) -> Vec<String> {
    let mut left = 64usize << 10;
    values.retain(|v| {
        let ok = v.len() <= left;
        left -= if ok { v.len() } else { 0 };
        ok
    });
    values
}

/// 開頭的數字；超過六位數就不採用。
fn num(values: Option<&Vec<String>>) -> Option<i64> {
    static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^[{S}]*(\d+)")).expect("內建的規則"));
    let m = NUM.captures(values?.first()?)?;
    digits(&m[1]).filter(|_| m[1].chars().count() <= 6)
}

fn load(path: &Path, ext: &str) -> R<Option<Parsed>> {
    load_as(path, ext, |_| ())
}

/// 只要文字，長度不一定有。
fn words(path: &Path, ext: &str) -> R<Option<Parsed>> {
    load_as(path, ext, |src| src.brief = true)
}

/// 照 mutagen 的規則讀；整個讀不到文字時，才用寬鬆的方法再找一次。只補沒有的欄位，格式與長度不動。
/// 沒有補到時，結果和原本的完全相同。`set` 是要怎麼讀，見 `Src`。
fn load_as(path: &Path, ext: &str, set: impl Fn(&mut Src)) -> R<Option<Parsed>> {
    if ext == "iso" {
        return guarded(|| disc(path).map(Some));
    }
    let mut old = false;
    let first = guarded(|| parse(path, ext, |src| {
        set(src);
        old = src.old;
    }));
    match &first {
        Ok(Some(p)) if loose::has_text(&p.raw) => return first,
        Err(e) if e.starts_with(UNREADABLE) => return first,
        _ => {}
    }
    if ext == "dff" && loose::has_text(&diin(path)) {
        return first;
    }
    let Ok(more) = guarded(|| loose::texts(path, old)) else { return first };
    if !loose::has_text(&more) {
        return first;
    }
    // 聲音看不懂的，仍然照實記成有問題
    let (mut p, err) = match first {
        Ok(p) => (p.unwrap_or_default(), None),
        Err(e) => (Parsed::default(), Some(e)),
    };
    for (k, v) in more {
        if p.raw.get(k).is_none_or(|old| clean(old).is_empty()) {
            p.raw.insert(k, v);
        }
    }
    // 有版權鎖的本來就有理由，補到文字也還是不能播
    p.err = err.or(p.err);
    Ok(Some(p))
}

/// SACD 的 ISO：整張的長度與專輯；一首一首的在 `sacd::songs`。
fn disc(path: &Path) -> R<Parsed> {
    use crate::sacd::{self, Stop};
    let d = sacd::serve::disc(path).map_err(|e| match e {
        Stop::Read(e) => format!("{UNREADABLE}{e}"),
        Stop::Other => "不是 SACD".into(),
        Stop::Bad(e) => e.into(),
    })?;
    let raw = [("album", &d.toc.album), ("albumartist", &d.toc.artist), ("artist", &d.toc.artist)].into_iter().filter(|x| !x.1.is_empty()).map(|(k, v)| (k, vec![v.clone()])).collect();
    Ok(Parsed { raw, dur: d.frames as f64 / sacd::toc::RATE as f64, rate: sacd::RATE, bits: 1, err: None })
}

/// DFF 沒有 ID3 時，寫在另一個區塊的曲名與演出者。
fn diin(path: &Path) -> Raw {
    guarded(|| Src::open(path).map_err(unread).and_then(|mut s| chunks::diin(&mut s))).unwrap_or_default()
}

/// 壞檔可能觸發程式錯誤；攔下來當作讀不到，不影響其他檔案。
fn guarded<T>(f: impl FnOnce() -> R<T>) -> R<T> {
    crate::steady::quiet(f).unwrap_or_else(|| Err("解析失敗".into()))
}

pub fn read(path: &Path) -> Value {
    described(path, load)
}

/// 0.8.0 讀到的樣子，要一字不差：舊的紀錄要認出搬走的檔案時才比得對。改了讀法的地方都要看 `Src::old`。
/// `bare` 是 0.7 以前的，不用寬鬆的方法。
pub(crate) fn plain(path: &Path, bare: bool) -> Value {
    described(path, |p, ext| if bare { guarded(|| parse(p, ext, |src| src.old = true)) } else { load_as(p, ext, |src| src.old = true) })
}

/// 存在資料庫裡的內容是不是整個沒讀到文字：只有聲音的規格，以及檔名看得出來的歌名與曲號。
pub(crate) fn bare(t: &Map<String, Value>) -> bool {
    t.iter().all(|(k, v)| v.is_null() || matches!(k.as_str(), "ok" | "err" | "dur" | "rate" | "bits" | "title" | "track" | "disc"))
}

/// 0.8.0 以前，APE、WavPack 有一項不是 UTF-8 就整個檔案算讀不到：沒有長度，整軌也不會分成歌。Python 版寫的也一樣有這幾個字。
pub(crate) fn torn(t: &Map<String, Value>) -> bool {
    t.get("err").and_then(Value::as_str).is_some_and(|e| e.contains("utf-8"))
}

/// 存在資料庫裡的內容可能不完整：0.8.0 以前，M4A 的自訂欄位（作詞、編曲、廠牌、編號）一項都不讀，APE、WavPack 的好幾個值黏在一起。
pub(crate) fn partial(path: &str, t: &Map<String, Value>) -> bool {
    let glued = |v: &Value| v.as_str().is_some_and(|s| s.contains('\0'));
    t.values().any(|v| glued(v) || v.as_array().is_some_and(|l| l.iter().any(glued)))
        || ext(path) == "m4a" && !["lyricist", "arranger", "label", "catalog", "isrc", "mb_album", "mb_artist", "mb_track"].iter().any(|k| t.contains_key(*k))
}

/// 存著的名稱可能不完整的欄位：ID3v1 每欄只有 30 個位元組，寫不進去的字是問號；0.8.0 以前旁邊有 APE 標籤也不看。
pub(crate) fn clipped(t: &Map<String, Value>) -> impl Iterator<Item = &'static str> + '_ {
    // 切在空白的，存的時候會少一個字。真的問號後面不會緊接著字
    let lost = |s: &str| s.starts_with('?') || s.contains("??") || s.split('?').skip(1).any(|r| r.starts_with(char::is_alphanumeric));
    let odd = move |s: &str| (29..=30).contains(&s.chars().count()) && s.chars().all(|c| c <= 'ÿ') || lost(s);
    ["title", "artist", "album"].into_iter().filter(move |k| t.get(*k).and_then(|v| v.as_str().or_else(|| v.get(0)?.as_str())).is_some_and(odd))
}

/// 這幾個欄位裡不是英文的字。
pub(crate) fn foreign<'a>(t: &'a Map<String, Value>, keys: &'a [&str]) -> impl Iterator<Item = &'a str> {
    t.iter().filter(|x| keys.is_empty() || keys.contains(&x.0.as_str())).flat_map(|(_, v)| v.as_array().map_or(vec![v], |l| l.iter().collect())).filter_map(Value::as_str).filter(|s| !s.is_ascii())
}

/// 存在資料庫裡的內容像是認錯編碼：0.8.0 以前，標成 Latin-1 的欄位一律當成西歐文字。
pub(crate) fn misread(path: &str, t: &Map<String, Value>) -> bool {
    if !has_id3(path) {
        return false;
    }
    crate::charset::doubt(foreign(t, &[]))
}

/// 字太少、單獨看認不出編碼的（`t` 是讀到的樣子）：有哪一種解開之後，專輯或人名是 `known` 認得的，就用那一種再讀一次。
pub(crate) fn hinted(path: &str, t: &Map<String, Value>, known: impl Fn(&str) -> bool) -> Option<Value> {
    if !misread(path, t) {
        return None;
    }
    let e = crate::charset::matching(foreign(t, &["album", "artist", "albumartist"]), known)?;
    Some(described(Path::new(path), |p, ext| guarded(|| parse(p, ext, |src| src.latin = Some(e)))))
}

fn described(path: &Path, load: impl Fn(&Path, &str) -> R<Option<Parsed>>) -> Value {
    static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:19|20)\d\d").expect("內建的規則"));
    static STEM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^\(?(?:(\d{{1,2}})[_-])?(\d{{1,3}})\)?(?:[{S}]*[-._][{S}]*|[{S}]+)(.+)$")).expect("內建的規則")
    });
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = ext(&name);
    let stem = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out = Map::new();
    let mut raw = Raw::new();
    match load(path, &ext).and_then(|p| match p {
        Some(Parsed { err: Some(e), raw: found, dur, rate, bits }) => {
            raw = found;
            // 有版權鎖的不能播，但長度與規格讀得到；看不懂聲音的沒有
            if dur > 0.0 {
                [("dur", json!(round2(dur))), ("rate", json!(rate)), ("bits", json!(bits))].into_iter().for_each(|(k, v)| drop(out.insert(k.into(), v)));
            }
            Err(e)
        }
        p => Ok(p.unwrap_or_default()),
    }) {
        Ok(p) => {
            raw = p.raw;
            out.insert("ok".into(), json!(true));
            out.insert("dur".into(), json!(round2(p.dur)));
            out.insert("rate".into(), json!(p.rate));
            out.insert("bits".into(), json!(if ext == "dsf" || ext == "dff" { 1 } else { p.bits }));
        }
        Err(e) => {
            out.insert("ok".into(), json!(false));
            out.insert("err".into(), json!(e));
        }
    }
    if ext == "dff" && raw.get("title").is_none_or(|t| clean(t).is_empty()) {
        raw.extend(diin(path));
    }
    let t: Raw = raw.iter().map(|(k, v)| (*k, fit(clean(v)))).filter(|(_, v)| !v.is_empty()).collect();
    for k in ["artist", "albumartist", "composer", "lyricist", "arranger"] {
        if let Some(v) = t.get(k) {
            out.insert(k.into(), json!(v));
        }
    }
    for k in ["title", "album", "genre", "label", "catalog", "isrc", "mb_album", "mb_artist", "mb_track"] {
        if let Some(v) = t.get(k) {
            out.insert(k.into(), json!(v[0]));
        }
    }
    let (mut track, mut disc) = (num(t.get("track")), num(t.get("disc")));
    let dates = t.get("date").or_else(|| t.get("copyright")).map(|d| d.join(" ")).unwrap_or_default();
    out.insert("year".into(), json!(YEAR.find(&dates).and_then(|m| digits(m.as_str()))));
    let m = STEM.captures(&stem);
    if let Some(m) = &m {
        track = track.filter(|n| *n != 0).or_else(|| digits(&m[2]));
        disc = disc.filter(|n| *n != 0).or_else(|| m.get(1).and_then(|d| digits(d.as_str())));
    }
    out.insert("track".into(), json!(track));
    out.insert("disc".into(), json!(disc));
    if !out.contains_key("title") {
        out.insert("title".into(), json!(m.map_or(stem.clone(), |m| strip(&m[3]).to_string())));
    }
    Value::Object(out)
}

/// `read` 的結果是不是因為檔案暫時讀不到。
pub fn unreadable(t: &Value) -> bool {
    t["err"].as_str().is_some_and(|e| e.starts_with(UNREADABLE))
}

/// 檔案裡寫好的音量平衡：增益（dB，以 -18 LUFS 為準）與峰值（1 是滿刻度）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Gains {
    pub track: Option<f64>,
    pub track_peak: Option<f64>,
    pub album: Option<f64>,
    pub album_peak: Option<f64>,
    /// 長度（秒），不知道時是 0
    pub seconds: f64,
}

impl Gains {
    /// 不可能是音樂的當作沒有，之後自己量。最吵的噪音約 -23 dB，安靜的古典約 +25 dB；有損壓縮解出來的峰值到不了 4。
    /// `loudness.rs` 的 `SAME` 用同樣的數字找出以前存下的。
    pub(crate) fn sane(self) -> Self {
        let gain = |g: Option<f64>| g.filter(|x| x.abs() <= 30.0);
        let peak = |p: Option<f64>| p.filter(|x| *x > 0.0 && *x <= 4.0);
        Self { track: gain(self.track), track_peak: peak(self.track_peak), album: gain(self.album), album_peak: peak(self.album_peak), ..self }
    }
}

/// 讀 ReplayGain 與 R128 的 tag；數值不合理的一律當作沒有。
pub fn gains(path: &Path) -> Gains {
    let ext = ext(&path.file_name().unwrap_or_default().to_string_lossy());
    let Ok(Some(p)) = load(path, &ext) else { return Gains::default() };
    let text = |k: &str| p.raw.get(k).and_then(|v| clean(v).into_iter().next());
    let gain = |k: &str| {
        let v = text(k)?.to_ascii_lowercase();
        strip(v.trim_end_matches("db")).parse::<f64>().ok()
    };
    // Opus 用 1/256 dB 的整數，以 -23 LUFS 為準
    let r128 = |k: &str| text(k)?.parse::<i16>().ok().map(|x| f64::from(x) / 256.0 + 5.0);
    let peak = |k: &str| text(k)?.parse::<f64>().ok();
    Gains {
        track: r128("r128_track").or_else(|| gain("rg_track")),
        track_peak: peak("rg_track_peak"),
        album: r128("r128_album").or_else(|| gain("rg_album")),
        album_peak: peak("rg_album_peak"),
        seconds: Some(p.dur).filter(|d| d.is_finite() && *d > 0.0).unwrap_or(0.0),
    }.sane()
}

/// 檔案裡的數字可能大到存不進資料庫；不合理的一律當作沒有。
pub fn sane(t: &mut Map<String, Value>) {
    for (k, top) in [("dur", 1e7), ("rate", 1e8), ("bits", 64.0)] {
        if t.get(k).is_some_and(|v| !v.is_null() && !v.as_f64().is_some_and(|x| (0.0..=top).contains(&x))) {
            t.insert(k.into(), json!(0));
        }
    }
    for k in ["track", "disc", "year"] {
        if !t.get(k).and_then(Value::as_i64).is_some_and(|x| (0..1_000_000).contains(&x)) {
            t.insert(k.into(), Value::Null);
        }
    }
}

/// 內嵌的第一選擇，不管解不解得開。
pub fn picture(path: &Path) -> Option<Vec<u8>> {
    pictures(path).ok()?.sorted().into_iter().next()
}

/// 音檔裡的圖。檔案讀不到時是 Err；內容看不懂只記在結果裡。
pub(crate) fn pictures(path: &Path) -> R<pics::Pics> {
    match guarded(|| pics::find(path)) {
        Err(e) if !e.starts_with(UNREADABLE) => Ok(pics::Pics::broken()),
        r => r,
    }
}

/// 標籤都找不到圖時，直接在檔案的頭尾找。
pub(crate) fn rough_picture(path: &Path) -> R<Option<Vec<u8>>> {
    match guarded(|| pics::rough(path)) {
        Err(e) if !e.starts_with(UNREADABLE) => Ok(None),
        r => r,
    }
}

pub(crate) use pics::{kind as image_kind, MAX_IMAGE};

/// 這幾首與這個資料夾的封面代號。檔案讀不到或縮圖存不進去時是 Err，下次再做。
pub fn cover(tracks: &[PathBuf], folder: &Path, cache: &Path) -> R<Option<String>> {
    let places = crate::cover::Places { first: tracks.to_vec(), folders: vec![folder.into()], all: Vec::new() };
    Ok(match places.find(cache)? {
        crate::cover::Hunted::Cover(c) => Some(c),
        _ => None,
    })
}

/// 自己檔案裡的圖片。看不懂時是 None，存不進去才是 Err。
pub(crate) fn local_image(data: &[u8], cache: &Path) -> R<Option<String>> {
    store_image(pics::trim(data), cache, open)
}

fn open(d: &[u8]) -> R<image::DynamicImage> {
    let size = |d: &[u8]| image::ImageReader::new(std::io::Cursor::new(d)).with_guessed_format().ok()?.into_dimensions().ok();
    // 先看尺寸：很小的檔案可以解開成好幾 GB
    let (w, h) = size(d).or_else(|| size(&pics::mend(d)?)).ok_or("圖片看不懂")?;
    if w as u64 * h as u64 > 100_000_000 {
        return Err("圖片太大".into());
    }
    image::load_from_memory(d).or_else(|e| match pics::mend(d) {
        Some(d) => image::load_from_memory(&d),
        None => Err(e),
    }).map_err(|e| e.to_string())
}

/// 網路上來的圖片：先看尺寸再解碼，一律重新編碼成 JPEG，原始內容不會留下。
pub fn outside_image(data: &[u8], cache: &Path) -> Option<String> {
    store_image(data, cache, bounded).ok()?
}

fn bounded(data: &[u8]) -> R<image::DynamicImage> {
    let mut r = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(8000), Some(8000), Some(200 << 20));
    r.limits(limits);
    r.decode().map_err(|e| e.to_string())
}

/// 一張圖的代號，也是檔名。
pub fn image_name(data: &[u8]) -> String {
    Sha1::digest(data).iter().map(|b| format!("{b:02x}")).collect::<String>()[..20].to_string()
}

/// 圖片看不懂時是 None，存不進去才是 Err。
fn store_image(data: &[u8], cache: &Path, decode: impl FnOnce(&[u8]) -> R<image::DynamicImage>) -> R<Option<String>> {
    let hash = image_name(data);
    let small = cache.join(format!("{hash}_s.jpg"));
    if !small.exists() {
        let Ok(img) = guarded(|| Ok(decode(data)?.into_rgb8())) else { return Ok(None) };
        let make = || guarded(|| {
            // 小張最後寫：它存在就代表兩張都完成
            thumbnail(&img, 900, &cache.join(format!("{hash}_l.jpg")))?;
            thumbnail(&img, 320, &small)
        });
        // 兩張專輯同圖、同時做時，Windows 會有一邊換不了檔名；等另一邊做完就好
        for wait in [20, 100] {
            match make() {
                Ok(()) => return Ok(Some(hash)),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(wait)),
            }
            if small.exists() {
                return Ok(Some(hash));
            }
        }
        make()?;
    }
    Ok(Some(hash))
}

/// 把存在資料庫裡的大張封面放回縮圖資料夾。內容可能來自別人給的備份檔，一樣先看尺寸。
pub fn put_image(hash: &str, large: &[u8], cache: &Path) -> R<()> {
    guarded(|| {
        let img = bounded(large)?.into_rgb8();
        thumbnail(&img, 900, &cache.join(format!("{hash}_l.jpg")))?;
        thumbnail(&img, 320, &cache.join(format!("{hash}_s.jpg")))
    })
}

/// 本機歌詞：旁邊同名的 .lrc 優先，其次是音檔裡的歌詞欄位。
pub fn lyrics(path: &Path) -> Option<String> {
    let side = path.with_extension("lrc");
    if fs::metadata(&side).is_ok_and(|m| m.is_file() && m.len() < 1 << 20) {
        if let Some(t) = fs::read(&side).ok().and_then(|b| crate::charset::lyrics(&b)).filter(|t| !strip(t).is_empty()) {
            return Some(t);
        }
    }
    let ext = ext(&path.file_name()?.to_string_lossy());
    let find = |p: R<Option<Parsed>>| p.ok()??.raw.get("lyrics").map(|v| v.join("\n")).filter(|t| t.len() < 1 << 20 && !strip(t).is_empty());
    find(guarded(|| parse(path, &ext, |src| (src.lyrics, src.brief) = (true, true)))).or_else(|| find(words(path, &ext)))
}

/// 排序用的欄位（多半是讀音），以及同一個檔案裡對應的原文。讀不到檔案、或讀到一半斷線時回傳 None。
pub fn sorts(path: &Path) -> Option<Map<String, Value>> {
    fs::metadata(path).ok()?;
    let ext = ext(&path.file_name()?.to_string_lossy());
    let raw = match words(path, &ext) {
        Err(e) if e.starts_with(UNREADABLE) => return None,
        r => r.ok().flatten().unwrap_or_default().raw,
    };
    let mut out = Map::new();
    for (k, src) in [("title_sort", ""), ("album_sort", ""), ("artist_sort", "artist"), ("albumartist_sort", "albumartist"), ("composer_sort", "composer")] {
        let Some(v) = raw.get(k).map(|v| clean(v)).filter(|v| !v.is_empty()) else { continue };
        out.insert(k.into(), json!(v));
        if let Some(from) = raw.get(src) {
            out.insert(src.into(), json!(clean(from)));
        }
    }
    Some(out)
}

/// 演出者的 MusicBrainz 編號，全部；資料庫裡只有第一個。讀不到檔案時回傳 None。
pub fn artist_ids(path: &Path) -> Option<std::collections::HashSet<String>> {
    let raw = words(path, &ext(&path.file_name()?.to_string_lossy())).ok()??.raw;
    Some(raw.get("mb_artist").map(|v| clean(v).into_iter().collect()).unwrap_or_default())
}

/// 寫在音檔裡的 CUE。只照原本的規則讀：多讀到的話，原本的一首會變成好幾首，最愛與紀錄就對不上了。
pub fn sheet(path: &Path) -> Option<String> {
    let ext = ext(&path.file_name()?.to_string_lossy());
    guarded(|| parse(path, &ext, |src| src.brief = true)).ok()??.raw.get("cuesheet")?.first().cloned()
}

fn thumbnail(img: &image::RgbImage, side: u32, dst: &Path) -> R<()> {
    // 先寫暫存檔再改名，中途關掉程式也不會留下半張圖；兩張專輯同圖時各寫各的
    let tmp = dst.with_extension(format!("{:?}.tmp", std::thread::current().id()));
    let mut out = std::io::BufWriter::new(fs::File::create(&tmp).map_err(|e| e.to_string())?);
    encode(img, side, &mut out)?;
    // 最後一段這時才真的寫進去；磁碟滿了不能當成完成
    out.flush().map_err(|e| e.to_string())?;
    drop(out);
    fs::rename(&tmp, dst).map_err(|e| e.to_string())
}

/// 給畫面看的一頁掃圖：縮到寬度 `side` 以內的 JPEG。看不懂、大得不合理的是 Err。
pub(crate) fn page(data: &[u8], side: u32) -> R<Vec<u8>> {
    guarded(|| {
        let img = open(pics::trim(data))?.into_rgb8();
        let mut out = Vec::new();
        encode(&img, side, &mut out)?;
        Ok(out)
    })
}

/// 寬度縮到 `side`、高度縮到兩倍以內，存成 JPEG。
fn encode(img: &image::RgbImage, side: u32, out: impl std::io::Write) -> R<()> {
    use fast_image_resize::{images::Image, images::ImageRef, PixelType, ResizeAlg, ResizeOptions, Resizer};
    let (w, h) = img.dimensions();
    let scale = (side as f64 / w as f64).min(side as f64 * 2.0 / h as f64).min(1.0);
    let fit = |x: u32| ((x as f64 * scale).round() as u32).max(1);
    let (tw, th) = (fit(w), fit(h));
    let from = ImageRef::new(w, h, img.as_raw(), PixelType::U8x3).map_err(|e| e.to_string())?;
    let mut to = Image::new(tw, th, PixelType::U8x3);
    let opt = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(fast_image_resize::FilterType::Lanczos3));
    Resizer::new().resize(&from, &mut to, &opt).map_err(|e| e.to_string())?;
    // 最長幾千點，放得進 16 位元。顏色不縮小，不然紅字的邊會糊
    let mut jpeg = jpeg_encoder::Encoder::new(out, 86);
    jpeg.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
    jpeg.encode(to.buffer(), tw as u16, th as u16, jpeg_encoder::ColorType::Rgb).map_err(|e| e.to_string())
}

/// 測試與工具用：檔名是否為支援的音檔。
pub fn is_audio(name: &str) -> bool {
    EXTS.contains(&ext(name).as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> Option<i64> {
        num(Some(&vec![s.to_string()]))
    }

    #[test]
    fn huge_numbers() {
        assert_eq!(n(&"9".repeat(5000)), None);
        assert_eq!(n("12345678901234567890"), None);
        assert_eq!(n("3/12"), Some(3));
        assert_eq!(n(" 07"), Some(7));
        assert_eq!(n("A1"), None);
    }

    /// 舊的紀錄要認得出搬走的檔案，`plain` 必須和 0.8.0 一字不差。答案是把這四個檔案交給 0.8.0 掃描得到的。
    #[test]
    fn plain_reads_like_0_8_0() {
        let tmp = tempfile::tempdir().unwrap();
        let ape = |list: &[(&str, &[u8])]| {
            let b: Vec<u8> = list.iter().flat_map(|(k, v)| [&(v.len() as u32).to_le_bytes()[..], &[0; 4], k.as_bytes(), &[0], v].concat()).collect();
            [&b[..], b"APETAGEX", &2000u32.to_le_bytes(), &(b.len() as u32 + 32).to_le_bytes(), &(list.len() as u32).to_le_bytes(), &[0; 12]].concat()
        };
        let id3 = |enc: u8, title: &[u8]| [&b"ID3\x04\0\0\0\0\0"[..], &[title.len() as u8 + 11], b"TIT2\0\0\0", &[title.len() as u8 + 1, 0, 0, enc], title].concat();
        let sound = [&[0xff, 0xfb, 0x90, 0][..], &[0; 413]].concat().repeat(8);
        let mut v1 = [&b"TAG"[..], &[0; 125]].concat();
        for (at, t) in [(3, "Hikari"), (33, "Utada"), (63, "Deep River"), (93, "2004")] {
            v1[at..at + t.len()].copy_from_slice(t.as_bytes());
        }
        v1[127] = 255;
        let mut wv = [0; 32];
        wv[..4].copy_from_slice(b"wvpk");
        wv[12..16].copy_from_slice(&(44100u32 * 200).to_le_bytes());
        wv[24..28].copy_from_slice(&(9u32 << 23 | 1).to_le_bytes());
        let part = |name: &[u8], b: &[u8]| [name, &(b.len() as u32).to_le_bytes(), b].concat();
        let fmt = [&[1, 0, 1, 0][..], &8000u32.to_le_bytes(), &8000u32.to_le_bytes(), &[1, 0, 8, 0]].concat();
        // 區塊名稱是大寫的，0.7 以前讀不到
        let wav = part(b"RIFF", &[&b"WAVE"[..], &part(b"fmt ", &fmt), &part(b"data", &[0; 8000]), &part(b"ID3 ", &id3(3, "光".as_bytes()))].concat());
        let list = [
            ("1.mp3", [&sound[..], &ape(&[("Title", "光".as_bytes())]), &v1].concat(), "光",
             r#"{"album":"Deep River","artist":["Utada"],"bits":0,"disc":null,"dur":0.22,"ok":true,"rate":44100,"title":"Hikari","track":null,"year":2004}"#),
            ("2.mp3", [&id3(0, b"\x83v\x83\x89\x83`\x83i")[..], &sound].concat(), "プラチナ",
             r#"{"bits":0,"disc":null,"dur":0.21,"ok":true,"rate":44100,"title":"\u0083v\u0083\u0089\u0083`\u0083i","track":null,"year":null}"#),
            ("3.wv", [&wv[..], &ape(&[("Title", "光".as_bytes()), ("Comment", b"\xb5\xf9")])].concat(), "光",
             r#"{"disc":null,"err":"invalid utf-8 sequence of 1 bytes from index 0","ok":false,"title":"光","track":null,"year":null}"#),
            ("4.wav", wav, "光",
             r#"{"bits":8,"disc":null,"dur":1.0,"ok":true,"rate":8000,"title":"光","track":null,"year":null}"#),
        ];
        for (name, data, title, old) in list {
            let p = tmp.path().join(name);
            fs::write(&p, data).unwrap();
            assert_eq!(plain(&p, false), serde_json::from_str::<Value>(old).unwrap(), "{name}");
            assert_eq!((&read(&p)["title"], &read(&p)["ok"]), (&json!(title), &json!(true)), "{name}");
        }
        assert_eq!(plain(&tmp.path().join("4.wav"), true)["title"], "4");
    }

    /// 太長的欄位當作沒有；原本三個就能超過資料庫一格的上限，讓整次掃描失敗。
    #[test]
    fn oversized_fields_are_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("檔名.flac");
        let c = |s: &str| [&(s.len() as u32).to_le_bytes()[..], s.as_bytes()].concat();
        let long = "\u{1}".repeat(1 << 20);
        let list: Vec<String> = [format!("title={long}"), format!("album={long}"), "genre=Anime".into(), format!("artist={long}")].into_iter()
            .chain((0..50_000).map(|i| format!("artist=歌手{i}"))).collect();
        let tag = [c(""), (list.len() as u32).to_le_bytes().to_vec(), list.iter().flat_map(|s| c(s)).collect()].concat();
        let mut info = [0u8; 34];
        info[10..13].copy_from_slice(&[0x0a, 0xc4, 0x42]);
        fs::write(&p, [&b"fLaC\0\0\0\x22"[..], &info, &[0x84, 0, 0, 0], &tag].concat()).unwrap();
        let t = read(&p);
        assert!(t["title"] == "檔名" && t["genre"] == "Anime" && t["artist"][0] == "歌手0");
        assert!(t["ok"] == true && t.get("album").is_none() && crate::text::dumps(&t).len() < 100_000);
    }

    /// 單色的圖壓縮後很小、解開很大：一張就要 1 GB 以上，而且好幾張同時處理。
    #[test]
    fn enormous_covers_are_skipped() {
        use std::io::Write;
        let (tmp, cache) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let png = |side: u32| {
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            (0..side).for_each(|_| z.write_all(&vec![0; side as usize / 8 + 1]).unwrap());
            let part = |name: &[u8], data: &[u8]| {
                let mut crc = flate2::Crc::new();
                crc.update(name);
                crc.update(data);
                [&(data.len() as u32).to_be_bytes()[..], name, data, &crc.sum().to_be_bytes()].concat()
            };
            let head = [&side.to_be_bytes()[..], &side.to_be_bytes(), &[1, 0, 0, 0, 0]].concat();
            [&b"\x89PNG\r\n\x1a\n"[..], &part(b"IHDR", &head), &part(b"IDAT", &z.finish().unwrap()), &part(b"IEND", b"")].concat()
        };
        for (side, ok) in [(800, true), (12_000, false)] {
            fs::write(tmp.path().join("cover.png"), png(side)).unwrap();
            assert_eq!(cover(&[], tmp.path(), cache.path()).unwrap().is_some(), ok, "{side}");
        }
    }

    /// 叫做 cover.jpg 的巨大檔案不能整個讀進記憶體；改用下一張。
    #[test]
    fn enormous_image_files_are_not_read() {
        let tmp = tempfile::tempdir().unwrap();
        fs::File::create(tmp.path().join("cover.jpg")).unwrap().set_len(100 << 20).unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(4, 4).write_to(&mut png, image::ImageFormat::Png).unwrap();
        fs::write(tmp.path().join("x.png"), png.into_inner()).unwrap();
        assert!(cover(&[], tmp.path(), tmp.path()).unwrap().is_some());
    }

    /// 內嵌歌詞的上限和歌詞檔相同，不會把幾百 MB 的欄位整個送到畫面。
    #[test]
    fn oversized_lyrics_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        for (n, ok) in [(1000, true), (2 << 20, false)] {
            let p = tmp.path().join("a.flac");
            let c = |s: &str| [&(s.len() as u32).to_le_bytes()[..], s.as_bytes()].concat();
            let tag = [c(""), vec![1, 0, 0, 0], c(&format!("lyrics={}", "x".repeat(n)))].concat();
            let mut info = [0u8; 34];
            info[10..13].copy_from_slice(&[0x0a, 0xc4, 0x42]);
            fs::write(&p, [&b"fLaC\0\0\0\x22"[..], &info, &[0x84, 0, 0, 0], &tag].concat()).unwrap();
            assert_eq!(lyrics(&p).is_some(), ok, "{n}");
        }
    }

    /// 好幾張專輯同一張圖、同時做：每一張都要有封面。
    #[test]
    fn the_same_picture_at_the_same_time() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(600, 600).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        for _ in 0..5 {
            let tmp = tempfile::tempdir().unwrap();
            std::thread::scope(|s| {
                let all: Vec<_> = (0..12).map(|_| s.spawn(|| local_image(&png, tmp.path()))).collect();
                all.into_iter().for_each(|t| assert!(t.join().unwrap().unwrap().is_some()));
            });
        }
    }

    #[test]
    fn sane_numbers() {
        let run = |v: Value| {
            let Value::Object(mut m) = v else { panic!() };
            sane(&mut m);
            Value::Object(m)
        };
        let big = json!({"dur": 1e300, "rate": 1e21, "bits": 1e21, "track": 1e21, "disc": -1, "year": 1e21});
        assert_eq!(run(big), json!({"dur": 0, "rate": 0, "bits": 0, "track": null, "disc": null, "year": null}));
        assert!(run(json!({"dur": null}))["dur"].is_null());
        let ok = json!({"dur": 200.5, "rate": 11289600, "bits": 1, "track": 3, "disc": 1, "year": 2019});
        assert_eq!(run(ok.clone()), ok);
    }

    #[test]
    fn extensions() {
        assert_eq!(ext("01.曲.FLAC"), "flac");
        assert_eq!(ext(".flac"), "");
        assert_eq!(ext("flac"), "");
        for name in ["._01.flac", "._01.曲.FLAC", "._盤.cue", "._cover.jpg", &format!("甲{MAIN_SEPARATOR}._01.mp3")] {
            assert_eq!(ext(name), "", "{name}");
        }
        assert_eq!((ext("_.flac"), ext(".a.flac"), ext(&format!("._甲{MAIN_SEPARATOR}01.mp3"))), ("flac".into(), "flac".into(), "mp3".into()));
        assert!(is_strip("\u{3000}x"));
    }

    fn is_strip(s: &str) -> bool {
        s.chars().next().is_some_and(crate::text::is_space)
    }
}
