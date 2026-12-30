//! 書背的顏色：從小張封面取主色與第二色。算一次就記住，五千張也只在第一次用到時算。
use crate::db::lock;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 封面代號 → 主色與第二色，各 6 個十六進位字；讀不到的封面是空字串。
type Map = HashMap<String, String>;

pub struct Tints {
    cache: PathBuf,
    known: Mutex<Option<Map>>,
    busy: AtomicBool,
}

impl Tints {
    pub fn new(cache: &Path) -> Arc<Self> {
        Arc::new(Self { cache: cache.into(), known: Mutex::new(None), busy: AtomicBool::new(false) })
    }

    fn file(&self) -> PathBuf {
        self.cache.join("tints.json")
    }

    fn load(&self) -> Map {
        let all: Map = std::fs::read(self.file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        all.into_iter().filter(|(_, v)| v.len() == 12 && v.bytes().all(|b| b.is_ascii_hexdigit())).collect()
    }

    /// 回傳已經知道的顏色，以及是不是全部都有了；缺的在背景補。
    pub fn get(self: &Arc<Self>, covers: Vec<String>) -> (BTreeMap<String, String>, bool) {
        let (mut out, mut missing) = (BTreeMap::new(), vec![]);
        {
            let mut known = lock(&self.known);
            let known = known.get_or_insert_with(|| self.load());
            for c in covers {
                match known.get(&c) {
                    Some(v) if v.is_empty() => {}
                    Some(v) => drop(out.insert(c, v.clone())),
                    None => missing.push(c),
                }
            }
        }
        let done = missing.is_empty();
        if !done && !self.busy.swap(true, Ordering::SeqCst) {
            let me = self.clone();
            std::thread::spawn(move || {
                me.fill(&missing);
                me.busy.store(false, Ordering::SeqCst);
            });
        }
        (out, done)
    }

    /// 重新掃描後，之前讀不到的封面再試一次。
    pub fn retry(&self) {
        lock(&self.known).iter_mut().for_each(|k| k.retain(|_, v| !v.is_empty()));
    }

    fn fill(&self, missing: &[String]) {
        for part in missing.chunks(200) {
            let new: Vec<_> = part.par_iter().map(|c| (c.clone(), tint(&self.cache.join(format!("{c}_s.jpg"))).unwrap_or_default())).collect();
            lock(&self.known).get_or_insert_default().extend(new);
        }
        // 讀不到的不記進檔案，下次開啟再試
        let all: BTreeMap<_, _> = lock(&self.known).iter().flatten().filter(|x| !x.1.is_empty()).map(|(k, v)| (k.clone(), v.clone())).collect();
        let tmp = self.file().with_extension("tmp");
        let saved = serde_json::to_vec(&all).map_err(|e| e.to_string()).and_then(|b| std::fs::write(&tmp, b).and_then(|()| std::fs::rename(&tmp, self.file())).map_err(|e| e.to_string()));
        if let Err(e) = saved {
            crate::log(&format!("無法儲存書背顏色：{e}"));
        }
    }
}

fn tint(file: &Path) -> Option<String> {
    let data = std::fs::read(file).ok()?;
    // 壞掉的圖不能讓整個背景工作停住
    let img = crate::steady::quiet(|| image::load_from_memory(&data).ok())??.into_rgb8();
    let [a, b] = two(&img)?;
    Some([a, b].iter().flatten().map(|v| format!("{v:02x}")).collect())
}

/// 最有代表性的兩色。面積大的分數高，鮮明的再加分，免得白底的封面全變成灰色。
fn two(img: &image::RgbImage) -> Option<[[u8; 3]; 2]> {
    let (w, h) = img.dimensions();
    let (dx, dy) = (w.div_ceil(48).max(1) as usize, h.div_ceil(48).max(1) as usize);
    let mut bins: BTreeMap<[u8; 3], (u32, [u32; 3])> = BTreeMap::new();
    for y in (0..h).step_by(dy) {
        for x in (0..w).step_by(dx) {
            let p = img.get_pixel(x, y).0;
            let b = bins.entry(p.map(|v| v >> 5)).or_default();
            b.0 += 1;
            (0..3).for_each(|c| b.1[c] += p[c] as u32);
        }
    }
    let total: u32 = bins.values().map(|b| b.0).sum();
    let mut all: Vec<([u8; 3], f32)> = bins.values().map(|(n, s)| {
        let c = s.map(|v| (v / n) as u8);
        let chroma = (c.iter().max().unwrap_or(&0) - c.iter().min().unwrap_or(&0)) as f32 / 255.0;
        (c, *n as f32 / total as f32 * (0.35 + chroma))
    }).collect();
    all.sort_by(|a, b| b.1.total_cmp(&a.1));
    let main = all.first()?.0;
    let far = |c: [u8; 3]| c.iter().zip(main).map(|(a, b)| (*a as f32 - b as f32).powi(2)).sum::<f32>().sqrt() / 441.0;
    let second = all.iter().max_by(|a, b| (a.1 * far(a.0)).total_cmp(&(b.1 * far(b.0)))).map_or(main, |x| x.0);
    Some([main, second])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paint(f: impl Fn(u32, u32) -> [u8; 3]) -> image::RgbImage {
        image::RgbImage::from_fn(320, 320, |x, y| image::Rgb(f(x, y)))
    }

    #[test]
    fn picks_the_colour_people_remember() {
        // 白底上的一塊紅：書背應該是紅的
        let [a, b] = two(&paint(|x, y| if x < 190 && y < 260 { [200, 30, 40] } else { [250, 250, 250] })).unwrap();
        assert_eq!((a, b), ([200, 30, 40], [250, 250, 250]));
        assert_eq!(two(&paint(|_, _| [12, 12, 12])).unwrap(), [[12; 3]; 2]);
    }

    #[test]
    fn remembers_and_survives_broken_files() {
        let tmp = tempfile::tempdir().unwrap();
        paint(|_, _| [10, 90, 200]).save(tmp.path().join("aa_s.jpg")).unwrap();
        std::fs::write(tmp.path().join("bb_s.jpg"), b"not a picture").unwrap();
        let want = || ["aa", "bb", "cc"].map(String::from).to_vec();
        let wait = |t: &Arc<Tints>| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let (m, done) = t.get(want());
                if done { return m }
                assert!(std::time::Instant::now() < end, "一直沒有算完");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        let tints = Tints::new(tmp.path());
        let first = wait(&tints);
        assert_eq!(first.len(), 1);
        // 掃描後補回來的封面會再算
        paint(|_, _| [200, 90, 10]).save(tmp.path().join("cc_s.jpg")).unwrap();
        assert!(tints.get(want()).1);
        tints.retry();
        assert_eq!(wait(&tints).len(), 2);
        // 算過的存在檔案裡，封面不在了也還有
        while !tmp.path().join("tints.json").exists() { std::thread::sleep(std::time::Duration::from_millis(20)) }
        std::fs::remove_file(tmp.path().join("aa_s.jpg")).unwrap();
        let again = Tints::new(tmp.path());
        assert_eq!(again.get(vec!["aa".into()]), (first, true));
    }
}
