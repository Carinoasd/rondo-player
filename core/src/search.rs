//! 搜尋：把整個音樂庫的名稱放進記憶體，打錯字、假名與全半形、新舊字、標點不同都找得到。
//!
//! 每一筆名稱先統一寫法（`fold`），再用位元運算逐筆比對，允許少數錯字。依相符程度與常聽程度排序。
use crate::discs;
use crate::ext::judge;
use crate::library::{self as lib, Result};
use crate::{romaji, text, works};
use rayon::prelude::*;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, OnceLock};
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

/// 舊字、異體字、繁體字與對應的日文新字，兩個一組。
const KANJI: &str = "乘乗亂乱亙亘亞亜佛仏來来假仮傳伝僞偽價価儉倹兒児內内兩両剎刹剩剰劍剣劑剤勞労勳勲勵励勸勧勻匀區区卷巻卻却參参吳呉咒呪啞唖單単噓嘘嚙噛嚴厳囑嘱圈圏國国圍囲圓円圖図團団增増墮堕壓圧壘塁壞壊壤壌壯壮壹壱壽寿奧奥奬奨妝粧孃嬢學学寢寝實実寫写寬寛寶宝將将專専對対屆届屬属峯峰峽峡嶽岳巖巌巢巣帶帯廁厠廢廃廣広廳庁彈弾彌弥彎弯彥彦徑径從従徵徴德徳恆恒悅悦惠恵惡悪惱悩慘惨應応懷懐戀恋戰戦戲戯戶戸戾戻拂払拔抜拜拝挾挟插挿揭掲搔掻搖揺搜捜摑掴擇択擊撃擔担據拠擴拡攝摂攪撹收収效効敕勅敘叙數数斷断晉晋晚晩晝昼暨曁曆暦曉暁曾曽會会枡桝查査條条棧桟稜棱榆楡榮栄樂楽樓楼樞枢樣様橫横檢検櫻桜權権歐欧歡歓步歩歲歳歷歴歸帰殘残殼殻毆殴每毎氣気污汚沒没涉渉淚涙淨浄淺浅渴渇潑溌溪渓溫温溼湿滯滞滿満潛潜澀渋澤沢濟済濤涛濱浜濾沪瀧滝瀨瀬灣湾焰焔燈灯燒焼營営爐炉爭争爲為牀床犧犠狀状狹狭獨独獵猟獸獣獻献瓣弁產産畫画當当疊畳疎疏痹痺瘦痩癡痴發発皋皐盜盗盡尽碎砕祕秘祿禄禦御禪禅禮礼禱祷稅税稱称稻稲穎頴穗穂穩穏穰穣竈竃竊窃粹粋糉粽絕絶絲糸經経綠緑緖緒緣縁縣県縱縦總総繫繋繡繍繩縄繪絵繼継續続纔才纖繊缺欠罐缶羣群聯連聰聡聲声聽聴肅粛脣唇脫脱腦脳腳脚膽胆臟臓臺台與与舉挙舊旧舍舎荔茘莊荘莖茎菸煙萊莱萬万蔣蒋蔥葱薰薫藏蔵藝芸藥薬蘆芦處処虛虚號号螢蛍蟲虫蠟蝋蠶蚕蠻蛮裝装覺覚覽覧觀観觸触說説謠謡證証譯訳譽誉讀読變変讓譲豐豊豫予貓猫貳弐賣売賴頼贊賛贗贋踐践輕軽輛輌轉転辨弁辭辞辯弁遞逓遥遙遲遅邊辺鄉郷酢醋醉酔醱醗醫医醬醤釀醸釋釈鋪舗錄録錢銭鍊錬鐵鉄鑄鋳鑛鉱閱閲關関陷陥隨随險険隱隠雙双雜雑雞鶏霸覇靈霊靜静顏顔顯顕餘余騷騒驅駆驗験驛駅髓髄體体髮髪鬥闘鱉鼈鷗鴎鹼鹸鹽塩麥麦麪麺麴麹黃黄黑黒默黙點点黨党齊斎齋斎齒歯齡齢龍竜龜亀斉斎眞真姬姫啟啓﨑崎嵜崎髙高濵浜邉辺嶋島嶌島槇槙凜凛淸清靑青裡裏衆眾冨富桒桑萠萌翆翠着著綫線牆墻緜綿曻昇舩船鈎鉤鬪闘";

/// 統一寫法：全半形、大小寫、重音、假名種類、新舊字；去掉空格、標點與長音。整個都是符號時保留符號。
pub fn fold(s: &str) -> String {
    static NEW: LazyLock<HashMap<char, char>> = LazyLock::new(|| {
        let mut c = KANJI.chars();
        std::iter::from_fn(|| Some((c.next()?, c.next()?))).collect()
    });
    let mut out = String::with_capacity(s.len());
    if s.is_ascii() {
        out.extend(s.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase() as char));
    } else {
        let mut put = |c: char| {
            let c = match c {
                'ァ'..='ヶ' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
                '々' => out.chars().last().unwrap_or(c),
                'ー' => return,
                c if !c.is_alphanumeric() => return,
                c => NEW.get(&c).copied().unwrap_or(c),
            };
            // ヴァ＝バ
            let b = match c { 'ぁ' => 'ば', 'ぃ' => 'び', 'ぇ' => 'べ', 'ぉ' => 'ぼ', _ => ' ' };
            if b != ' ' && out.ends_with('ぶ') && out.len() >= 3 && s.contains(['ヴ', 'ゔ', 'ｳ']) {
                out.pop();
                out.push(b);
            } else {
                out.push(if c == 'ゔ' { 'ぶ' } else { c });
            }
        };
        if s.chars().all(judge::easy) {
            s.chars().for_each(|c| put(c.to_ascii_lowercase()));
        } else {
            text::norm(s).nfkd().filter(|c| !is_combining_mark(*c) || matches!(c, '\u{3099}' | '\u{309a}')).nfc().for_each(put);
        }
    }
    if out.is_empty() { text::norm(s) } else { out }
}

/// 名稱存成 16 位元：常用的字都在這個範圍，其餘的取低位，只差在極少見的字會混在一起。
fn code(s: &str) -> impl Iterator<Item = u16> + '_ {
    s.chars().map(|c| c as u32 as u16)
}

/// 一筆名稱：主要的名稱，加上次要的（演出者）。
struct Row {
    id: u32,
    at: u32,
    mid: u32,
    /// 曲目所屬的專輯在清單裡的位置；專輯則是哪一套多片套裝，不是的是 0
    album: u32,
}

#[derive(Default)]
struct List {
    text: Vec<u16>,
    rows: Vec<Row>,
    /// 播放次數
    plays: Vec<AtomicU32>,
    /// 讀音接在一起；每一段是第幾筆、從哪裡開始
    spell: String,
    also: Vec<(u32, u32)>,
}

/// 編號對到的讀音，已經收成同一種寫法。一筆可以有好幾種。
pub type Spelt = HashMap<i64, Vec<String>>;

/// 名稱以外也能找到的寫法。`key` 把查詢的字收成和讀音相同的寫法，不能轉換時是空的。
pub struct Readings {
    pub people: Spelt,
    pub albums: Spelt,
    pub tracks: Spelt,
    pub key: fn(&str) -> String,
}

impl List {
    fn add(&mut self, id: i64, name: &str, more: &str, album: u32, plays: u32) {
        let at = self.text.len() as u32;
        self.text.extend(code(&fold(name)));
        let mid = self.text.len() as u32;
        if !more.is_empty() {
            self.text.extend(code(&fold(more)));
        }
        self.rows.push(Row { id: id as u32, at, mid, album });
        self.plays.push(plays.into());
    }

    /// 接在後面。
    fn join(mut self, mut more: Self) -> Self {
        let n = self.text.len() as u32;
        self.rows.extend(more.rows.into_iter().map(|r| Row { at: r.at + n, mid: r.mid + n, ..r }));
        self.text.append(&mut more.text);
        self.plays.append(&mut more.plays);
        self
    }

    fn spell(&mut self, by: &Spelt) {
        for (i, r) in self.rows.iter().enumerate() {
            for s in by.get(&i64::from(r.id)).into_iter().flatten().filter(|s| !s.is_empty()) {
                self.also.push((i as u32, self.spell.len() as u32));
                self.spell.push_str(s);
            }
        }
        self.also.shrink_to_fit();
        self.spell.shrink_to_fit();
    }

    /// 第 `n` 段讀音。
    fn spelling(&self, n: usize) -> &str {
        &self.spell[self.also[n].1 as usize..self.also.get(n + 1).map_or(self.spell.len(), |x| x.1 as usize)]
    }

    /// 讀音整段相同或開頭相同的，相同的在前。讀音會把不同的字收成一種，只比中間的一段太容易誤中。
    fn read(&self, q: &str) -> Vec<(bool, usize)> {
        let mut hits: Vec<(bool, usize)> = self.also.iter().enumerate().map(|(n, (i, _))| (self.spelling(n), *i as usize)).filter(|x| x.0.starts_with(q)).map(|x| (x.0 != q, x.1)).collect();
        hits.sort_by_key(|h| (h.1, h.0));
        hits.dedup_by_key(|h| h.1);
        hits
    }

    /// 有這一段字的每一筆，在 `out` 裡記一個位元。整份文字一次看過去，比一筆一筆比快得多。
    fn mark(&self, q: &[u16], out: &mut [u64]) {
        let (Some(first), Some(last)) = (q.first(), q.last()) else { return };
        let Some(end) = (self.text.len() + 1).checked_sub(q.len()) else { return };
        let mut row = 0;
        for (n, (a, b)) in self.text[..end].chunks(64).zip(self.text[q.len() - 1..].chunks(64)).enumerate() {
            // 不提早停，編譯器才會換成一次比很多字的指令
            if !a.iter().zip(b).fold(false, |any, (a, b)| any | ((a == first) & (b == last))) {
                continue;
            }
            for at in (n * 64..).zip(a).filter(|x| x.1 == first).map(|x| x.0) {
                if self.text[at..].starts_with(q) {
                    while self.rows.get(row + 1).is_some_and(|r| r.at as usize <= at) {
                        row += 1;
                    }
                    out[row / 64] |= 1 << (row % 64);
                }
            }
        }
    }

    fn get(&self, i: usize) -> (&[u16], &[u16]) {
        let r = &self.rows[i];
        let end = self.rows.get(i + 1).map_or(self.text.len(), |n| n.at as usize);
        (&self.text[r.at as usize..r.mid as usize], &self.text[r.mid as usize..end])
    }
}

pub struct Index {
    people: List,
    albums: List,
    tracks: List,
    /// 編號是在 `named` 裡的位置
    works: List,
    named: Arc<Vec<works::Work>>,
    key: Option<fn(&str) -> String>,
    /// 「打一句話就放歌」認得的名字，第一次用到才整理
    names: OnceLock<Arc<crate::say::Names>>,
}

/// 要找的一個詞。
struct Word {
    len: usize,
    code: Vec<u16>,
    /// 放寬錯字時才要
    mask: OnceLock<Vec<u64>>,
    /// 容許錯幾個字
    slack: u32,
}

impl Word {
    fn new(s: &str) -> Self {
        let code: Vec<u16> = code(s).take(64).collect();
        let slack = match code.len() { 0..=3 => 0, 4..=7 => 1, _ => 2 };
        Self { len: code.len(), code, mask: OnceLock::new(), slack }
    }

    /// 名稱裡至少要有其中一段才可能相符，用來先挑過。
    /// 放寬時切成比容許的錯多一段：錯一個字只弄壞一段，總有一段是好的。只有接縫兩邊的字對調會一次弄壞兩段，所以接縫對調過、連在一起的也算一段。
    fn parts(&self, fuzzy: bool) -> Vec<Vec<u16>> {
        let k = if fuzzy { self.slack as usize + 1 } else { 1 };
        let cut = |i: usize| i * self.len / k;
        (0..k).flat_map(|from| (from + 1..=k).map(move |to| (from, to))).map(|(from, to)| {
            let mut q = self.code.clone();
            (from + 1..to).for_each(|i| q.swap(cut(i) - 1, cut(i)));
            q[cut(from)..cut(to)].to_vec()
        }).collect()
    }

    /// 在 `t` 裡找最像的一段，回傳差幾個字（漏字、多字、換字、相鄰對調各算一個）。
    fn near(&self, t: &[u16]) -> u32 {
        if self.len == 0 || t.len() + (self.slack as usize) < self.len {
            return u32::MAX;
        }
        let mask = self.mask.get_or_init(|| {
            let mut mask = vec![0; 1 << 16];
            self.code.iter().enumerate().for_each(|(i, c)| mask[*c as usize] |= 1 << i);
            mask
        });
        let last = 1u64 << (self.len - 1);
        let (mut vp, mut vn, mut d0, mut old, mut d, mut best) = (!0u64, 0u64, 0u64, 0u64, self.len as u32, self.len as u32);
        for c in t {
            let m = mask[*c as usize];
            let swap = ((!d0 & m) << 1) & old;
            d0 = swap | (((m & vp).wrapping_add(vp)) ^ vp) | m | vn;
            let (hp, hn) = (vn | !(d0 | vp), d0 & vp);
            if hp & last != 0 {
                d += 1;
            } else if hn & last != 0 {
                d -= 1;
                best = best.min(d);
            }
            let x = hp << 1;
            vp = (hn << 1) | !(d0 | x);
            vn = d0 & x;
            old = m;
        }
        best
    }

    fn within(&self, t: &[u16]) -> bool {
        let Some((first, rest)) = self.code.split_first() else { return false };
        t.len() >= self.len && t[..=t.len() - self.len].iter().enumerate().any(|(i, c)| c == first && t[i + 1..].starts_with(rest))
    }

    /// 這個詞和一段名稱有多像，0 到 1；不像就是 0。
    fn score(&self, t: &[u16], fuzzy: bool) -> f32 {
        let d = if fuzzy { self.near(t) } else if self.within(t) { 0 } else { u32::MAX };
        if d > if fuzzy { self.slack } else { 0 } {
            return 0.0;
        }
        let cover = self.len.min(t.len()) as f32 / t.len().max(self.len) as f32;
        let s = if d == 0 && self.len == t.len() { 1.0 } else if d == 0 && t.starts_with(&self.code) { 0.7 + 0.2 * cover } else { 0.6 + 0.2 * cover };
        s * 0.7f32.powi(d as i32)
    }
}

/// 照順序取出人物、專輯、曲目的內容。找到多片套裝裡的一片，就是找到那一套。
fn show(db: &Connection, got: &[Vec<i64>]) -> Result<Value> {
    let (homes, mut seen) = (discs::homes(db)?, HashSet::new());
    let albums: Vec<i64> = got[1].iter().map(|i| homes.get(i).copied().unwrap_or(*i)).filter(|i| seen.insert(*i)).collect();
    let order = |mut v: Vec<Value>, ids: &[i64]| {
        let at: HashMap<i64, usize> = ids.iter().enumerate().map(|x| (*x.1, x.0)).collect();
        v.sort_by_key(|x| x["id"].as_i64().and_then(|i| at.get(&i).copied()));
        v
    };
    let people = lib::rows(db, &format!("SELECT id,name,n,is_char FROM people WHERE n>0 AND id IN ({})", lib::marks(got[0].len())), got[0].iter().map(|i| (*i).into()).collect())?;
    Ok(json!({"people": order(people, &got[0]), "albums": order(lib::albums_by_id(db, &albums)?, &albums), "tracks": lib::tracks_by_id(db, &got[2])?}))
}

impl Index {
    pub fn build(db: &Connection) -> Result<Self> {
        Self::of(db, Arc::new(works::all(db)?))
    }

    /// 作品已經整理好的時候用。
    pub(crate) fn of(db: &Connection, named: Arc<Vec<works::Work>>) -> Result<Self> {
        let e = |e: rusqlite::Error| e.to_string();
        let mut x = Self { people: List::default(), albums: List::default(), tracks: List::default(), works: List::default(), named, key: None, names: OnceLock::new() };
        let mut plays: HashMap<i64, u32> = HashMap::new();
        let mut each = crate::brought::own(db, |_| Some(1))?;
        for (path, n) in db.prepare(crate::brought::IMPORTED).map_err(e)?.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).map_err(e)?.collect::<rusqlite::Result<Vec<_>>>().map_err(e)? {
            each.entry(path).or_default().0 += n;
        }
        let mut q = db.prepare("SELECT t.id FROM files f JOIN tracks t ON t.id=f.id WHERE f.path=?").map_err(e)?;
        for (path, (n, _)) in each {
            if let Some(id) = q.query_row([path], |r| r.get(0)).optional().map_err(e)? {
                plays.insert(id, n as u32);
            }
        }
        let mut at: HashMap<i64, u32> = HashMap::new();
        // 多片套裝的每一片照自己的名稱放，完全相同的只放一筆；整套的名稱和每一片都不同時再放一筆
        let homes = discs::homes(db)?;
        let mut same: HashMap<(i64, String, String), u32> = HashMap::new();
        let mut q = db.prepare("SELECT id,title,COALESCE(artist,'') FROM (SELECT id,title,artist,year,0 last FROM albums WHERE n>0 UNION ALL SELECT s.main,s.title,a.artist,a.year,1 FROM lb_disc s JOIN albums a ON a.id=s.album_id WHERE s.main=a.id) ORDER BY last,year DESC,id").map_err(e)?;
        let mut rows = q.query([]).map_err(e)?;
        while let Some(r) = rows.next().map_err(e)? {
            let (id, title, artist): (i64, String, String) = r.try_into().map_err(e)?;
            let (n, main) = (x.albums.rows.len() as u32, homes.get(&id).copied().unwrap_or(0));
            let n = if main == 0 { n } else { *same.entry((main, title.clone(), artist.clone())).or_insert(n) };
            at.entry(id).or_insert(n);
            if n as usize == x.albums.rows.len() {
                x.albums.add(id, &title, &artist, main as u32, 0);
            }
        }
        let mut q = db.prepare("SELECT id,title,artist,album_id FROM tracks").map_err(e)?;
        // 名稱接在一起放，十萬個小字串會讓記憶體零零碎碎，用完也還不回去
        let (mut text, mut all) = (String::new(), Vec::new());
        let mut rows = q.query([]).map_err(e)?;
        while let Some(r) = rows.next().map_err(e)? {
            let mut put = |i: usize| -> Result<Option<std::ops::Range<usize>>> {
                let from = text.len();
                Ok(r.get_ref(i).map_err(e)?.as_str().ok().map(|s| { text.push_str(s); from..text.len() }))
            };
            all.push((put(1)?, r.get::<_, i64>(0).map_err(e)?, put(2)?, r.get::<_, i64>(3).map_err(e)?));
        }
        let name = |r: &Option<std::ops::Range<usize>>| r.clone().map(|r| &text[r]);
        all.par_sort_unstable_by(|a, b| name(&a.0).cmp(&name(&b.0)).then(a.1.cmp(&b.1)));
        // 五萬首的名稱要一個字一個字換寫法，分給每個核心做
        x.tracks = all.par_chunks(4096).map(|part| {
            let mut l = List::default();
            for (title, id, artist, album) in part {
                let album = at.get(album).copied().unwrap_or_default();
                l.add(*id, name(title).unwrap_or_default(), name(artist).unwrap_or_default(), album, plays.get(id).copied().unwrap_or(0));
            }
            l
        }).collect::<Vec<_>>().into_iter().fold(List::default(), List::join);
        for (r, n) in x.tracks.rows.iter().zip(&x.tracks.plays) {
            if let Some(p) = x.albums.plays.get(r.album as usize) {
                p.fetch_add(n.load(Relaxed), Relaxed);
            }
        }
        let mut heard: HashMap<i64, u32> = HashMap::new();
        let mut q = db.prepare("SELECT person_id,char_id FROM credits WHERE track_id=?").map_err(e)?;
        for (id, n) in &plays {
            let mut rows = q.query([id]).map_err(e)?;
            while let Some(r) = rows.next().map_err(e)? {
                for p in [r.get::<_, Option<i64>>(0).map_err(e)?, r.get(1).map_err(e)?].into_iter().flatten() {
                    *heard.entry(p).or_default() += n;
                }
            }
        }
        let mut q = db.prepare("SELECT id,name,n FROM people WHERE n>0 ORDER BY n DESC,id").map_err(e)?;
        let mut rows = q.query([]).map_err(e)?;
        while let Some(r) = rows.next().map_err(e)? {
            let id = r.get(0).map_err(e)?;
            x.people.add(id, r.get_ref(1).map_err(e)?.as_str().unwrap_or_default(), "", 0, r.get::<_, u32>(2).map_err(e)? / 4 + heard.get(&id).copied().unwrap_or(0));
        }
        for (i, w) in x.named.iter().enumerate() {
            x.works.add(i as i64, &w.name, "", 0, 0);
        }
        // 只有假名與字母的名稱直接換成羅馬字
        let by: Spelt = x.named.iter().enumerate().map(|(i, w)| (i as i64, vec![romaji::key(&w.name)])).collect();
        x.works.spell(&by);
        for l in [&mut x.people, &mut x.albums, &mut x.tracks, &mut x.works] {
            l.text.shrink_to_fit();
            l.rows.shrink_to_fit();
            l.plays.shrink_to_fit();
        }
        Ok(x)
    }

    /// 加上讀音，打羅馬字也找得到漢字。
    pub fn spelt(mut self, by: &Readings) -> Self {
        self.people.spell(&by.people);
        self.albums.spell(&by.albums);
        self.tracks.spell(&by.tracks);
        self.key = Some(by.key);
        self
    }

    /// 這些人物、專輯、曲目的讀音；離線的手機沒有索引，要帶著走。
    pub fn readings(&self, people: &HashSet<i64>, albums: &HashSet<i64>, tracks: &HashSet<i64>) -> [HashMap<i64, Vec<&str>>; 3] {
        [(&self.people, people), (&self.albums, albums), (&self.tracks, tracks)].map(|(l, ids)| {
            let mut out: HashMap<i64, Vec<&str>> = HashMap::new();
            for (n, (i, _)) in l.also.iter().enumerate() {
                let id = i64::from(l.rows[*i as usize].id);
                if ids.contains(&id) {
                    out.entry(id).or_default().push(l.spelling(n));
                }
            }
            out
        })
    }

    fn rank(&self, list: &List, whole: &Word, words: &[Word], fuzzy: bool, top: usize) -> Vec<i64> {
        self.hits(list, whole, words, fuzzy, top).into_iter().map(|h| i64::from(list.rows[h.1].id)).collect()
    }

    /// 可能相符的每一筆，一筆一個位元；其他的一定不符，不必算分數。
    fn some(&self, list: &List, whole: &Word, words: &[Word], fuzzy: bool) -> Vec<u64> {
        let find = |l: &List, w: &Word| {
            let mut out = vec![0u64; l.rows.len().div_ceil(64)];
            w.parts(fuzzy).iter().for_each(|q| l.mark(q, &mut out));
            out
        };
        let mut out = find(list, whole);
        if words.len() > 1 {
            let mut all = vec![!0u64; out.len()];
            for w in words {
                let mut own = find(list, w);
                // 專輯名稱裡有的也算
                let up = if std::ptr::eq(list, &self.tracks) { find(&self.albums, w) } else { Vec::new() };
                if up.iter().any(|b| *b != 0) {
                    for (i, r) in list.rows.iter().enumerate() {
                        own[i / 64] |= (up[r.album as usize / 64] >> (r.album % 64) & 1) << (i % 64);
                    }
                }
                all.iter_mut().zip(own).for_each(|(a, b)| *a &= b);
            }
            out.iter_mut().zip(all).for_each(|(a, b)| *a |= b);
        }
        out
    }

    fn hits(&self, list: &List, whole: &Word, words: &[Word], fuzzy: bool, top: usize) -> Vec<(f32, usize)> {
        let above = |r: &Row| -> &[u16] { if std::ptr::eq(list, &self.tracks) { self.albums.get(r.album as usize).0 } else { &[] } };
        let one = |i: usize| -> Option<(f32, usize)> {
            let (name, more) = list.get(i);
            let mut s = whole.score(name, fuzzy);
            if words.len() > 1 {
                // 每個詞都要出現：在名稱、演出者或專輯名稱裡
                let (mut sum, mut own) = (0.0, false);
                for w in words {
                    let a = w.score(name, fuzzy);
                    let b = w.score(more, fuzzy) * 0.9;
                    let mut best = a.max(b);
                    if best == 0.0 {
                        best = w.score(above(&list.rows[i]), fuzzy) * 0.7;
                    }
                    if best == 0.0 {
                        sum = 0.0;
                        break;
                    }
                    own |= a > 0.0;
                    sum += best;
                }
                s = s.max(sum / words.len() as f32 * if own { 0.95 } else { 0.5 });
            } else {
                s = s.max(whole.score(more, fuzzy) * 0.6);
            }
            (s > 0.0).then(|| (s + self.heard(list, i), i))
        };
        let some = self.some(list, whole, words, fuzzy);
        let some: Vec<usize> = some.iter().enumerate().flat_map(|(n, b)| (0..64).filter(move |i| b >> i & 1 == 1).map(move |i| n * 64 + i)).collect();
        let mut hits: Vec<(f32, usize)> = some.into_par_iter().with_min_len(4096).filter_map(one).collect();
        hits.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        // 多片套裝只留最像的那一筆，才不會把別的專輯擠掉
        if std::ptr::eq(list, &self.albums) {
            let mut seen = HashSet::new();
            hits.retain(|h| list.rows[h.1].album == 0 || seen.insert(list.rows[h.1].album));
        }
        hits.truncate(top);
        hits
    }

    /// 歌名加上作曲、作詞、編曲者。
    fn credited(&self, db: &Connection, words: &[Word]) -> Result<Vec<i64>> {
        let mut theirs = Vec::new();
        for w in words {
            let who = self.rank(&self.people, w, &[], false, 50);
            theirs.push(lib::ids(db, &format!("SELECT DISTINCT track_id FROM credits WHERE person_id IN ({})", lib::marks(who.len())), who.into_iter().map(Into::into).collect())?);
        }
        let want: HashSet<i64> = theirs.iter().flatten().copied().collect();
        let at: HashMap<u32, usize> = self.tracks.rows.iter().enumerate().filter(|x| want.contains(&x.1.id.into())).map(|x| (x.1.id, x.0)).collect();
        let mut hits: Vec<(f32, usize)> = Vec::new();
        for (k, list) in theirs.into_iter().enumerate() {
            let rest: Vec<&Word> = words.iter().enumerate().filter(|x| x.0 != k).map(|x| x.1).collect();
            for t in list {
                let Some(i) = u32::try_from(t).ok().and_then(|t| at.get(&t).copied()) else { continue };
                let (name, more) = self.tracks.get(i);
                let s: Vec<f32> = rest.iter().map(|w| w.score(name, false).max(w.score(more, false) * 0.6)).collect();
                if s.iter().all(|s| *s > 0.0) {
                    hits.push((s.iter().sum::<f32>() / s.len() as f32 + self.heard(&self.tracks, i), i));
                }
            }
        }
        hits.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        hits.dedup_by_key(|h| h.1);
        hits.truncate(60);
        Ok(hits.into_iter().map(|h| i64::from(self.tracks.rows[h.1].id)).collect())
    }

    /// 常聽的往前。要聽過約二十次，才會超過歌名完全相同、但沒聽過的。
    fn heard(&self, list: &List, i: usize) -> f32 {
        let n = list.plays[i].load(Relaxed) as f32;
        (0.12 * n.ln_1p()).min(0.5)
    }

    pub fn find(&self, db: &Connection, q: &str) -> Result<Value> {
        let mut words: Vec<String> = q.split(text::is_space).map(fold).filter(|w| !w.is_empty()).collect();
        if words.iter().any(|w| w.contains(char::is_alphanumeric)) {
            words.retain(|w| w.contains(char::is_alphanumeric)); // 夾在中間的斜線、破折號
        }
        let whole = fold(q);
        if whole.is_empty() {
            return Ok(json!({"people": [], "albums": [], "tracks": [], "works": []}));
        }
        if !whole.contains(char::is_alphanumeric) {
            // 只打符號：照原本的寫法找
            let find = |table: &str, more: &str, top: usize| lib::ids(db, &format!("SELECT id FROM {table} WHERE instr(norm,?){more} ORDER BY length(norm),id LIMIT {top}"), vec![whole.clone().into()]);
            let mut r = show(db, &[find("people", " AND n>0", 24)?, find("albums", " AND n>0", 24)?, find("tracks", "", 60)?])?;
            r["works"] = json!([]);
            return Ok(r);
        }
        let (whole, words): (Word, Vec<Word>) = (Word::new(&whole), words.iter().take(8).map(|w| Word::new(w)).collect());
        let lists = [(&self.people, 24), (&self.albums, 24), (&self.tracks, 60)];
        // 打了標點符號時，原本的寫法也相同的往前
        let raw = Some(text::norm(q)).filter(|r| r.chars().any(|c| !c.is_alphanumeric()));
        let mut got = Vec::new();
        for ((l, n), table) in lists.iter().zip(["people", "albums", "tracks"]) {
            let mut hits = self.hits(l, &whole, &words, false, if raw.is_some() { 200 } else { *n });
            if let Some(raw) = &raw {
                let ids: Vec<rusqlite::types::Value> = [raw.clone().into()].into_iter().chain(hits.iter().map(|h| i64::from(l.rows[h.1].id).into())).collect();
                let same: HashSet<i64> = lib::ids(db, &format!("SELECT id FROM {table} WHERE instr(norm,?)>0 AND id IN ({})", lib::marks(hits.len())), ids)?.into_iter().collect();
                hits.iter_mut().filter(|h| same.contains(&i64::from(l.rows[h.1].id))).for_each(|h| h.0 += 0.3);
                hits.sort_by(|a, b| b.0.total_cmp(&a.0));
                hits.truncate(*n);
            }
            got.push(hits.into_iter().map(|h| i64::from(l.rows[h.1].id)).collect::<Vec<_>>());
        }
        // 讀音相符的排在原文相符的後面；太短的字誤中太多
        if let Some(q) = self.key.map(|k| k(q)).filter(|k| k.chars().count() >= 3) {
            for (g, (l, n)) in got.iter_mut().zip(lists) {
                let mut hits = l.read(&q);
                hits.sort_by(|a, b| a.0.cmp(&b.0).then(self.heard(l, b.1).total_cmp(&self.heard(l, a.1))).then(a.1.cmp(&b.1)));
                let have: HashSet<i64> = g.iter().copied().collect();
                g.extend(hits.into_iter().map(|h| i64::from(l.rows[h.1].id)).filter(|i| !have.contains(i)));
                g.truncate(n);
            }
        }
        // 專輯的筆記裡寫到的排在最後；只打一個字的話太多張都有
        if whole.len > 1 {
            let mut seen: HashSet<i64> = got[1].iter().copied().collect();
            let has = |t: &str| { let t: Vec<u16> = code(&fold(t)).collect(); whole.within(&t) || words.iter().all(|w| w.within(&t)) };
            got[1].extend(crate::edit::notes(db)?.into_iter().filter(|n| has(&n.1) && seen.insert(n.0)).map(|n| n.0).take(24));
        }
        // 完全找不到的那一類才放寬
        for (g, (l, n)) in got.iter_mut().zip(lists) {
            if g.is_empty() {
                *g = self.rank(l, &whole, &words, true, n);
            }
        }
        if words.len() > 1 {
            if got[0].is_empty() {
                // 分別是幾個人，或歌名加人名：名字完全相同的才列
                let l = &self.people;
                got[0] = (0..l.rows.len()).filter(|i| words.iter().any(|w| w.code == l.get(*i).0)).map(|i| i64::from(l.rows[i].id)).take(24).collect();
            }
            if got[2].is_empty() {
                got[2] = self.credited(db, &words)?;
            }
        }
        let mut r = show(db, &got)?;
        r["works"] = json!(self.found_works(db, q, &whole, &words)?);
        Ok(r)
    }

    /// 作品。打錯字時要和整個名稱差不多長才算，不然常常只是碰巧有一段像。
    fn found_works(&self, db: &Connection, q: &str, whole: &Word, words: &[Word]) -> Result<Vec<Value>> {
        let l = &self.works;
        let mut got: Vec<usize> = self.hits(l, whole, words, false, 12).into_iter().map(|h| h.1).collect();
        if let Some(q) = Some(romaji::key(q)).filter(|k| k.chars().count() >= 3) {
            let mut hits = l.read(&q);
            hits.sort();
            hits.retain(|h| !got.contains(&h.1));
            got.extend(hits.into_iter().map(|h| h.1));
        }
        if got.is_empty() {
            let near = |i: usize| l.get(i).0.len().abs_diff(whole.len) <= whole.slack as usize;
            got = self.hits(l, whole, &[], true, 12).into_iter().map(|h| h.1).filter(|i| near(*i)).collect();
        }
        works::list(db, &got.into_iter().take(12).map(|i| &self.named[i]).collect::<Vec<_>>())
    }

    pub(crate) fn names(&self, db: &Connection) -> Result<Arc<crate::say::Names>> {
        if let Some(n) = self.names.get() {
            return Ok(n.clone());
        }
        let n = Arc::new(crate::say::Names::build(db)?);
        Ok(self.names.get_or_init(|| n).clone())
    }

    /// 每個詞都原原本本找得到：在名稱、演出者或專輯名稱裡，不放寬。
    pub fn found(&self, q: &str) -> bool {
        let words: Vec<Word> = q.split(text::is_space).map(fold).filter(|w| w.contains(char::is_alphanumeric)).take(8).map(|w| Word::new(&w)).collect();
        let whole = Word::new(&fold(q));
        whole.len > 0 && [&self.people, &self.albums, &self.tracks, &self.works].iter().any(|l| !self.hits(l, &whole, &words, false, 1).is_empty())
    }

    /// 剛聽完一首。
    pub fn played(&self, id: i64) {
        let Some(i) = self.tracks.rows.iter().position(|r| i64::from(r.id) == id) else { return };
        self.tracks.plays[i].fetch_add(1, Relaxed);
        if let Some(a) = self.albums.plays.get(self.tracks.rows[i].album as usize) {
            a.fetch_add(1, Relaxed);
        }
    }

    /// 佔用的記憶體。
    pub fn bytes(&self) -> usize {
        [&self.people, &self.albums, &self.tracks, &self.works].iter().map(|l| l.text.capacity() * 2 + l.rows.capacity() * 16 + l.plays.capacity() * 4 + l.spell.capacity() + l.also.capacity() * 8).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手機離線時用網頁自己的寫法（`phone-find.js`）：字表要一樣，同一份題目兩邊的答案也要一樣。
    #[test]
    fn the_phone_spells_the_same_way() {
        assert!(include_str!("../../web/phone-find.js").contains(&format!("const KANJI = '{KANJI}'")));
        for x in serde_json::from_str::<Vec<[String; 3]>>(include_str!("../tests/fixtures/spelling.json")).unwrap() {
            assert_eq!((fold(&x[0]), crate::romaji::key(&x[0])), (x[1].clone(), x[2].clone()), "{}", x[0]);
        }
    }

    #[test]
    fn folds_spelling_variants() {
        for (a, b) in [("サーチライト", "ｻｰﾁﾗｲﾄ"), ("さーちらいと", "サチライト"), ("澤城 遙", "沢城遥"), ("戰鬪國", "戦闘国"), ("ヴァイオレット", "バイオレット"), ("ヴ", "ブ"), ("Étoile", "ＥＴＯＩＬＥ"),
            ("佐々木", "佐佐木"), ("Re:birth-day", "re birthday"), ("サクラ*サク〜！", "さくらさく"), ("が", "か\u{3099}")] {
            assert_eq!(fold(a), fold(b), "{a} {b}");
        }
        for (a, b) in [("か", "が"), ("は", "ぱ"), ("恋", "愛"), ("→", "?"), ("ぶあ", "ば")] {
            assert_ne!(fold(a), fold(b), "{a} {b}");
        }
        assert_eq!((fold("→").as_str(), fold(" 　").as_str()), ("→", ""));
    }

    /// 羅馬字找得到漢字，但排在原文相符的後面；太短或在中間的不算。
    #[test]
    fn readings_come_after_the_name_itself() {
        let mut db = lib::connect(&tempfile::tempdir().unwrap().keep().join("library.db")).unwrap();
        for (i, (title, artist)) in [("星空", "梶浦由記"), ("Hoshizora", "Kajiura"), ("別の歌", "別人")].into_iter().enumerate() {
            let t = json!({"ok": true, "title": title, "album": title, "artist": [artist], "track": 1, "dur": 200});
            db.execute("INSERT INTO files(path,mtime,size,tags,added) VALUES(?,1,1,?,1)", (format!("/{i}.flac"), t.to_string())).unwrap();
        }
        lib::rebuild(&mut db, &[]).unwrap();
        let id = |sql: &str| lib::ids(&db, sql, vec![]).unwrap()[0];
        let by = Readings {
            people: HashMap::from([(id("SELECT id FROM people WHERE name='梶浦由記'"), vec!["kajiurayuki".into(), "yukikajiura".into()])]),
            albums: HashMap::new(),
            tracks: HashMap::from([(id("SELECT id FROM tracks WHERE title='星空'"), vec!["hoshizora".into()])]),
            key: |s| if s.is_ascii() { s.to_lowercase().replace(' ', "") } else { String::new() },
        };
        let names = |x: &Index, q: &str, k: &str, f: &str| x.find(&db, q).unwrap()[k].as_array().unwrap().iter().map(|v| v[f].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let x = Index::build(&db).unwrap();
        assert_eq!(names(&x, "kajiura", "people", "name"), ["Kajiura"]);
        let x = x.spelt(&by);
        assert_eq!(names(&x, "kajiura", "people", "name"), ["Kajiura", "梶浦由記"]);
        assert_eq!(names(&x, "Yuki Kaji", "people", "name"), ["梶浦由記"]);
        assert_eq!(names(&x, "hoshi", "tracks", "title"), ["Hoshizora", "星空"]);
        assert!(!names(&x, "ka", "people", "name").contains(&"梶浦由記".into()) && !names(&x, "shizora", "tracks", "title").contains(&"星空".into()));
    }

    /// 先挑過之後，該找到的一筆都不能少：短短幾種字湊出來的名稱，和每一筆都算的結果相同。
    #[test]
    fn nothing_is_lost_by_looking_first() {
        let mut r = fastrand::Rng::with_seed(5);
        let mut found = [0, 0];
        for round in 0..400 {
            let kinds = [2, 3, 5, 9][round % 4];
            let mut some = |n: usize| (0..n).map(|_| char::from(b'a' + r.u8(0..kinds))).collect::<String>();
            let mut l = List::default();
            for i in 0..130 {
                let (a, b) = (some(i % 17), some(i % 5));
                l.add(i as i64, &a, &b, 0, 0);
            }
            let q = some(1 + round % 13);
            let w = Word::new(&q);
            for fuzzy in [false, true] {
                let mut bits = vec![0u64; l.rows.len().div_ceil(64)];
                w.parts(fuzzy).iter().for_each(|p| l.mark(p, &mut bits));
                for i in 0..l.rows.len() {
                    let (a, b) = l.get(i);
                    if w.score(a, fuzzy) > 0.0 || w.score(b, fuzzy) > 0.0 {
                        found[usize::from(fuzzy)] += 1;
                        assert!(bits[i / 64] >> (i % 64) & 1 == 1, "{q} {i} {fuzzy}");
                    }
                }
            }
        }
        assert!(found[0] > 1000 && found[1] > found[0], "{found:?}");
    }

    /// 常見的字走捷徑，結果要和一個一個查表相同；「…」會被丟掉，但有它就不走捷徑。
    #[test]
    fn the_short_way_gives_the_same_spelling() {
        let all: Vec<char> = (0..=0xffff).filter_map(char::from_u32).filter(|c| judge::easy(*c)).collect();
        assert!(all.len() > 21_000);
        let mut r = fastrand::Rng::with_seed(7);
        let one = all.iter().map(|c| format!("a{c}")).chain((0..20_000).map(|_| (0..6).map(|_| if r.bool() { all[r.usize(..all.len())] } else { all[r.usize(..400)] }).collect()));
        for s in one {
            let long = format!("…{s}");
            if !fold(&long).starts_with('.') {
                assert_eq!(fold(&s), fold(&long), "{s}");
            }
            assert_eq!(judge::tkey(&s), judge::tkey(&long), "{s}");
        }
    }

    #[test]
    fn counts_one_slip_as_one() {
        let near = |q: &str, t: &str| Word::new(q).near(&code(t).collect::<Vec<_>>());
        for (q, t, d) in [("moonlight", "glassmoonlight", 0), ("moonlihgt", "glassmoonlight", 1), ("monlight", "moonlight", 1), ("mooonlight", "moonlight", 1), ("moonnigth", "moonlight", 2), ("薄明之夢", "薄明の夢", 1), ("a", "", u32::MAX)] {
            assert_eq!(near(q, t), d, "{q} {t}");
        }
        let long = "あ".repeat(80);
        assert_eq!(near(&long, &long), 0);
    }
}
