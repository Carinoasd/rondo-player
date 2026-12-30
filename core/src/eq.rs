//! 參數式等化器：設定的檢查與匯入、頻率響應、給 mpv 的濾鏡。
use serde_json::{json, Map, Value};
use std::f64::consts::PI;

const BANDS: usize = 40;
const SETS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Peak,
    Low,
    High,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Band {
    pub on: bool,
    pub kind: Kind,
    pub f: f64,
    pub g: f64,
    pub q: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Set {
    pub id: i64,
    pub name: String,
    /// 沒有指定時自動算：剛好讓最高點不超過原本的音量
    pub preamp: Option<f64>,
    pub bands: Vec<Band>,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Peak => "peak",
            Kind::Low => "low",
            Kind::High => "high",
        }
    }
}

impl Band {
    fn json(&self) -> Value {
        json!({"on": self.on, "kind": self.kind.name(), "f": self.f, "g": self.g, "q": self.q})
    }

    fn parse(v: &Value) -> Option<Self> {
        let n = |k: &str, a: f64, b: f64| v[k].as_f64().filter(|x| (a..=b).contains(x));
        let kind = [Kind::Peak, Kind::Low, Kind::High].into_iter().find(|k| v["kind"] == k.name())?;
        Some(Self { on: v["on"].as_bool().unwrap_or(true), kind, f: n("f", 10.0, 20000.0)?, g: n("g", -30.0, 30.0)?, q: n("q", 0.05, 30.0)? })
    }

    /// 在頻率 `at` 的增益（dB）。公式與 ffmpeg 的 equalizer、lowshelf、highshelf 相同（RBJ）。
    fn gain(&self, at: f64, rate: f64) -> f64 {
        let (a, w) = (10f64.powf(self.g / 40.0), 2.0 * PI * self.f / rate);
        let (c, al) = (w.cos(), w.sin() / (2.0 * self.q));
        let s = 2.0 * a.sqrt() * al;
        let (b, d) = match self.kind {
            Kind::Peak => ([1.0 + al * a, -2.0 * c, 1.0 - al * a], [1.0 + al / a, -2.0 * c, 1.0 - al / a]),
            Kind::Low => ([a * ((a + 1.0) - (a - 1.0) * c + s), 2.0 * a * ((a - 1.0) - (a + 1.0) * c), a * ((a + 1.0) - (a - 1.0) * c - s)],
                          [(a + 1.0) + (a - 1.0) * c + s, -2.0 * ((a - 1.0) + (a + 1.0) * c), (a + 1.0) + (a - 1.0) * c - s]),
            Kind::High => ([a * ((a + 1.0) + (a - 1.0) * c + s), -2.0 * a * ((a - 1.0) + (a + 1.0) * c), a * ((a + 1.0) + (a - 1.0) * c - s)],
                           [(a + 1.0) - (a - 1.0) * c + s, 2.0 * ((a - 1.0) - (a + 1.0) * c), (a + 1.0) - (a - 1.0) * c - s]),
        };
        let x = 2.0 * PI * at / rate;
        let power = |k: [f64; 3]| {
            let re = k[0] + k[1] * x.cos() + k[2] * (2.0 * x).cos();
            let im = k[1] * x.sin() + k[2] * (2.0 * x).sin();
            re * re + im * im
        };
        10.0 * (power(b) / power(d)).log10()
    }
}

impl Set {
    pub fn json(&self) -> Value {
        json!({"id": self.id, "name": self.name, "preamp": self.preamp, "bands": self.bands.iter().map(Band::json).collect::<Vec<_>>()})
    }

    /// 任何一個數字不合理就整組不收。
    pub fn parse(v: &Value) -> Option<Self> {
        let name: String = v["name"].as_str()?.chars().filter(|c| !c.is_control()).take(80).collect::<String>().trim().into();
        let preamp = match &v["preamp"] {
            Value::Null => None,
            p => Some(p.as_f64().filter(|x| (-40.0..=20.0).contains(x))?),
        };
        let bands = v["bands"].as_array().filter(|b| b.len() <= BANDS)?.iter().map(Band::parse).collect::<Option<_>>()?;
        Some(Self { id: v["id"].as_i64().unwrap_or(0), name: if name.is_empty() { "EQ".into() } else { name }, preamp, bands })
    }

    /// 所有頻段合起來在 `at` 的增益，不含前級。
    pub fn gain(&self, at: f64, rate: f64) -> f64 {
        self.bands.iter().filter(|b| b.on).map(|b| b.gain(at, rate)).sum()
    }

    pub fn peak(&self) -> f64 {
        // 一直看到可表示的最高頻率，並且看每一個頻段的中心；高取樣率時，高頻的頻段會延伸到更上面
        [44100.0, 192_000.0].into_iter().flat_map(|rate| {
            let top: f64 = rate / 2.0 - 1.0;
            (0..=960).map(move |i| 10.0 * (top / 10.0).powf(f64::from(i) / 960.0)).chain(self.bands.iter().map(|b| b.f)).map(move |f| self.gain(f, rate))
        }).fold(0.0, f64::max)
    }

    pub fn preamp(&self) -> f64 {
        self.preamp.unwrap_or_else(|| -(self.peak() * 10.0).ceil() / 10.0)
    }

    /// 開了等化器之後，聽起來比原本大聲多少（dB，含前級）。用來在比較時把兩邊調成一樣大聲，
    /// 否則大聲的那一邊總是聽起來比較好。音樂的能量大致每個八度相同（粉紅噪音），再乘上 BS.1770 的加權。
    pub fn loudness(&self) -> f64 {
        const RATE: f64 = 48000.0;
        let k = [Band { on: true, kind: Kind::High, f: 1681.97, g: 4.0, q: 0.7072 }];
        let (mut with, mut without) = (0.0, 0.0);
        for i in 0..=600 {
            let f = 20.0 * 1000f64.powf(f64::from(i) / 600.0);
            // 高通：38.1 Hz、Q 0.5，寫成 (f²/(f²+f0²))²
            let low = (f * f / (f * f + 38.135 * 38.135)).powi(2);
            let w = 10f64.powf(k[0].gain(f, RATE) / 10.0) * low;
            with += w * 10f64.powf(self.gain(f, RATE) / 10.0);
            without += w;
        }
        self.preamp() + 10.0 * (with / without).log10()
    }

    /// 比較時的「關閉」：不經過等化器，只調成一樣大聲。不會超過原本的音量，免得破音。
    pub fn matched(&self) -> f64 {
        self.loudness().min(0.0)
    }

    /// 濾鏡鏈裡屬於等化器的一段。
    pub fn stage(&self) -> String {
        let mut s = format!("volume=volume={:.3}dB:precision=double", self.preamp());
        for b in self.bands.iter().filter(|b| b.on && b.g != 0.0) {
            let name = match b.kind {
                Kind::Peak => "equalizer",
                Kind::Low => "lowshelf",
                Kind::High => "highshelf",
            };
            s += &format!(",{name}=f={:.3}:t=q:w={:.5}:g={:.3}", b.f, b.q, b.g);
        }
        s
    }

    /// AutoEq 的 `ParametricEQ.txt`（Equalizer APO 格式）。看不懂的頻段不略過，直接說明是哪一行。
    pub fn import(name: &str, text: &str) -> Result<Self, String> {
        let (mut preamp, mut bands, mut drawn) = (None, Vec::new(), None);
        if text.len() > 64 << 10 {
            return Err("檔案太大".into());
        }
        for (i, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default().trim();
            let wrong = || format!("第 {} 行看不懂：{}", i + 1, line.chars().take(80).collect::<String>());
            let Some((head, rest)) = line.split_once(':') else {
                if line.is_empty() { continue } else { return Err(wrong()) }
            };
            let words: Vec<String> = rest.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
            let head = head.trim().to_ascii_lowercase();
            if head == "preamp" {
                preamp = Some(words.first().and_then(|w| w.trim_end_matches("db").parse::<f64>().ok()).filter(|x| (-40.0..=20.0).contains(x)).ok_or_else(wrong)?);
                continue;
            }
            // 對所有裝置、所有聲道的宣告沒有作用；指定某一個的就不能當成全部
            if matches!(head.as_str(), "device" | "channel") && words == ["all"] {
                continue;
            }
            if head == "graphiceq" && drawn.is_none() {
                drawn = Some(points(rest).ok_or_else(wrong)?);
                continue;
            }
            if !head.starts_with("filter") {
                return Err(wrong());
            }
            let on = match words.first().map(String::as_str) {
                Some("on") => true,
                Some("off") => false,
                _ => return Err(wrong()),
            };
            let kind = match words.get(1).map(String::as_str) {
                Some("pk" | "peq" | "modal") => Kind::Peak,
                Some("ls" | "lsc" | "lsq") => Kind::Low,
                Some("hs" | "hsc" | "hsq") => Kind::High,
                // 匯出時沒用到的格子
                Some("none") | None if !on => continue,
                _ => return Err(wrong()),
            };
            let after = |k: &str| words.iter().position(|w| w == k).and_then(|i| words.get(i + 1)?.parse::<f64>().ok());
            // 「LSC 9 dB Fc …」：斜率，每八度幾 dB
            let slope = (words.get(3).map(String::as_str) == Some("db")).then(|| words[2].parse::<f64>().ok().filter(|s| *s > 0.0 && *s <= 12.0));
            // 頻寬（八度）換成 Q；其他看不懂的寫法不猜
            let q = match (words.iter().any(|w| w == "q"), words.iter().any(|w| w == "bw")) {
                (true, false) => after("q").ok_or_else(wrong)?,
                (false, true) if kind == Kind::Peak => after("oct").map(|n| 2f64.powf(n).sqrt() / (2f64.powf(n) - 1.0)).ok_or_else(wrong)?,
                (false, false) if slope.is_some() && matches!(words[1].as_str(), "lsc" | "hsc") => {
                    let a = 10f64.powf(after("gain").ok_or_else(wrong)? / 40.0);
                    1.0 / ((a + 1.0 / a) * (12.0 / slope.flatten().ok_or_else(wrong)? - 1.0) + 2.0).sqrt()
                }
                (false, false) if slope.is_none() => std::f64::consts::FRAC_1_SQRT_2,
                _ => return Err(wrong()),
            };
            if words.iter().any(|w| w == "khz") {
                return Err(wrong());
            }
            let v = json!({"on": on, "kind": kind.name(), "f": after("fc").ok_or_else(wrong)?, "g": after("gain").ok_or_else(wrong)?, "q": q});
            bands.push(Band::parse(&v).ok_or_else(wrong)?);
        }
        if let Some(points) = drawn {
            if !bands.is_empty() {
                return Err("GraphicEQ 和頻段不能放在同一個檔案".into());
            }
            let (level, fitted) = fit(&points)?;
            (preamp, bands) = (Some(((preamp.unwrap_or(0.0) + level) * 100.0).round() / 100.0), fitted);
        }
        if bands.is_empty() {
            return Err("檔案裡沒有頻段".into());
        }
        Self::parse(&json!({"name": name, "preamp": preamp, "bands": bands.iter().map(Band::json).collect::<Vec<_>>()})).ok_or_else(|| "數值超出範圍".into())
    }
}

/// `GraphicEQ: 20 -1.5; 21 -1.4; …`：頻率由低到高的曲線。
fn points(text: &str) -> Option<Vec<(f64, f64)>> {
    let p: Vec<(f64, f64)> = text.split(';').map(str::trim).filter(|x| !x.is_empty()).map(|x| {
        let mut w = x.split_whitespace().map(|n| n.parse::<f64>().ok());
        match (w.next(), w.next(), w.next()) {
            (Some(Some(f)), Some(Some(g)), None) if (1.0..=100_000.0).contains(&f) && (-60.0..=30.0).contains(&g) => Some((f, g)),
            _ => None,
        }
    }).collect::<Option<_>>()?;
    (p.len() >= 2 && p.len() <= 2000 && p.windows(2).all(|w| w[0].0 < w[1].0)).then_some(p)
}

/// 用三分之一八度一個的 31 個頻段逼近一條曲線，回傳前級與頻段。逼近不了就說明，不拿不像的充數。
fn fit(points: &[(f64, f64)]) -> Result<(f64, Vec<Band>), String> {
    const RATE: f64 = 48000.0;
    let want = |f: f64| {
        let i = points.partition_point(|p| p.0 <= f);
        match (i.checked_sub(1).map(|i| points[i]), points.get(i)) {
            (Some(a), Some(b)) => a.1 + (b.1 - a.1) * (f / a.0).ln() / (b.0 / a.0).ln(),
            (Some(a), None) => a.1,
            (None, b) => b.map_or(0.0, |b| b.1),
        }
    };
    let grid: Vec<f64> = (0..=240).map(|i| 20.0 * 1000f64.powf(f64::from(i) / 240.0)).collect();
    let mut bands: Vec<Band> = (-17..=13).map(|k| Band { on: true, kind: Kind::Peak, f: (1000.0 * 2f64.powf(f64::from(k) / 3.0)).clamp(20.0, 20000.0), g: 0.0, q: 2.0 }).collect();
    let (n, mut level) = (bands.len() + 1, 0.0);
    // 頻段的增益和它的 dB 近似成正比，重複幾次就會收斂
    for _ in 0..12 {
        let mut m = vec![vec![0.0; n + 1]; n];
        for f in &grid {
            let mut row: Vec<f64> = bands.iter().map(|b| { let g = if b.g.abs() < 0.1 { 1.0 } else { b.g }; Band { g, ..b.clone() }.gain(*f, RATE) / g }).collect();
            row.push(1.0);
            for i in 0..n {
                for j in 0..n {
                    m[i][j] += row[i] * row[j];
                }
                m[i][n] += row[i] * want(*f);
            }
        }
        // 相鄰頻段互相抵銷的解沒有意義，稍微偏好小的增益
        for (i, r) in m.iter_mut().enumerate().take(n - 1) {
            r[i] += 0.05;
        }
        let x = solve(m).ok_or("這條曲線無法換成頻段")?;
        bands.iter_mut().zip(&x).for_each(|(b, g)| b.g = (g.clamp(-30.0, 30.0) * 100.0).round() / 100.0);
        level = x[n - 1];
    }
    let off = grid.iter().map(|f| (bands.iter().map(|b| b.gain(*f, RATE)).sum::<f64>() + level - want(*f)).abs()).fold(0.0, f64::max);
    if off.is_nan() || off > 2.0 {
        return Err(format!("這條曲線變化太陡，換成頻段會差到 {off:.1} dB"));
    }
    Ok((level, bands))
}

/// 高斯消去法；每一列最後是右邊的值。
fn solve(mut m: Vec<Vec<f64>>) -> Option<Vec<f64>> {
    let n = m.len();
    for i in 0..n {
        let p = (i..n).max_by(|a, b| m[*a][i].abs().total_cmp(&m[*b][i].abs()))?;
        m.swap(i, p);
        if m[i][i].abs() < 1e-9 {
            return None;
        }
        let top = m[i].clone();
        for (_, row) in m.iter_mut().enumerate().filter(|(r, _)| *r != i) {
            let k = row[i] / top[i];
            row.iter_mut().zip(&top).for_each(|(a, b)| *a -= k * b);
        }
    }
    Some((0..n).map(|i| m[i][n] / m[i][i]).collect())
}

/// 耳機交叉饋送的強度、範圍與先降多少。左右聲道的低頻互相混一點，像在聽喇叭；0 是關閉。
/// 降的量是脈衝響應絕對值總和的倒數（取樣率到 352.8 kHz），什麼內容都不會超過原本的最大值。
pub const CROSS: [(f64, f64, f64); 3] = [(0.15, 0.5, 0.714), (0.3, 0.5, 0.611), (0.45, 0.6, 0.563)];

pub fn cross(strength: usize) -> Option<String> {
    let (s, r, level) = CROSS.get(strength.checked_sub(1)?)?;
    Some(format!("crossfeed=strength={s}:range={r}:level_in={level}:level_out=1"))
}

/// 把各段處理串成給 mpv 的一條濾鏡；一段都沒有時就完全不加，音訊路徑不變。
///
/// 全程用 64 位元計算，只在最後轉成輸出用的浮點數。低於 44.1 kHz 的來源先升頻，否則高頻的頻段會超出
/// 可表示的範圍而整串失效；其他取樣率不變。兩端的取樣率都要寫，否則 ffmpeg 無法決定升頻時的取樣率。
pub fn chain(stages: &[String]) -> Option<String> {
    link(stages, None)
}

/// 同上；`rate` 有值時固定成那個取樣率與雙聲道，SOFA 的響應是照它算的。
pub fn link(stages: &[String], rate: Option<u32>) -> Option<String> {
    if let Some(r) = rate {
        // 檔名裡可能有中括號，所以寫長度而不用中括號包
        let g = format!("aformat=sample_fmts=dblp:sample_rates={r}:channel_layouts=stereo,{},aformat=sample_fmts=flt:sample_rates={r}", stages.join(","));
        return Some(format!("lavfi=graph=%{}%{g}", g.len()));
    }
    let rates = RATES.map(|r| r.to_string()).join("|");
    (!stages.is_empty()).then(|| format!("lavfi=[aformat=sample_fmts=dblp:sample_rates={rates},{},aformat=sample_fmts=flt:sample_rates={rates}]", stages.join(",")))
}

/// 照原本的取樣率處理的。
const RATES: [i64; 14] = [44100, 48000, 88200, 96000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000, 1_411_200, 1_536_000, 2_822_400, 5_644_800];

/// 要先升頻才能處理的取樣率（22.05、32、64 kHz 等），升到多少。更高的是 DSD，不必。
pub fn lift(song: i64) -> Option<u32> {
    ((1..384_000).contains(&song) && !RATES.contains(&song)).then(|| crate::sofa::rate(song))
}

/// 所有設定，以及每個輸出裝置用哪一組。
#[derive(Clone, Debug, Default)]
pub struct Eq {
    pub sets: Vec<Set>,
    /// 裝置 -> (哪一組, 是否開啟)
    pub devices: Vec<(String, i64, bool)>,
}

impl Eq {
    pub fn load(v: &Value) -> Self {
        let sets: Vec<Set> = v["sets"].as_array().into_iter().flatten().filter_map(Set::parse).collect();
        let devices = v["devices"].as_object().into_iter().flatten().filter_map(|(k, d)| {
            let id = d["set"].as_i64().filter(|i| sets.iter().any(|s| s.id == *i))?;
            Some((k.clone(), id, d["on"].as_bool().unwrap_or(false)))
        }).collect();
        Self { sets, devices }
    }

    pub fn json(&self) -> Value {
        let d: Map<String, Value> = self.devices.iter().map(|(k, id, on)| (k.clone(), json!({"set": id, "on": on}))).collect();
        json!({"sets": self.sets.iter().map(Set::json).collect::<Vec<_>>(), "devices": d})
    }

    /// 這個裝置現在生效的一組；沒開就是沒有。
    pub fn active(&self, device: &str) -> Option<&Set> {
        let (_, id, _) = self.devices.iter().find(|d| d.0 == device && d.2)?;
        self.sets.iter().find(|s| s.id == *id)
    }

    pub fn save(&mut self, mut s: Set) -> Result<i64, String> {
        if let Some(old) = self.sets.iter_mut().find(|o| o.id == s.id) {
            *old = s.clone();
            return Ok(s.id);
        }
        if self.sets.len() >= SETS {
            return Err("已經太多組了".into());
        }
        s.id = self.sets.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        self.sets.push(s.clone());
        Ok(s.id)
    }

    pub fn delete(&mut self, id: i64) {
        self.sets.retain(|s| s.id != id);
        self.devices.retain(|d| d.1 != id);
    }

    pub fn select(&mut self, device: &str, id: i64, on: bool) -> bool {
        let known = self.sets.iter().any(|s| s.id == id);
        if known {
            self.devices.retain(|d| d.0 != device);
            self.devices.push((device.into(), id, on));
        }
        known
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_to_do_means_no_filter() {
        assert_eq!(chain(&[]), None);
    }

    const TEXT: &str = "Preamp: -6.2 dB\r\nFilter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.70\r\nFilter 2: ON PK Fc 8021 Hz Gain -3.4 dB Q 1.83\r\nFilter 3: OFF HSC Fc 10000 Hz Gain 2.0 dB Q 0.70\r\n";

    #[test]
    fn imports_autoeq() {
        let s = Set::import("HD 650", TEXT).unwrap();
        assert_eq!((s.preamp, s.bands.len(), s.bands[0].kind, s.bands[1].f, s.bands[2].on), (Some(-6.2), 3, Kind::Low, 8021.0, false));
        assert_eq!(Set::parse(&s.json()), Some(s.clone()));
        assert!(!s.stage().contains("highshelf"), "關掉的頻段不進濾鏡");
        for (bad, why) in [("", "沒有頻段"), ("Preamp: -6 dB", "沒有頻段"), ("Filter 1: ON XX Fc 1 Hz", "第 1 行"), ("你好", "第 1 行"),
                           ("Preamp: 0 dB\nFilter 1: ON PK Fc 1000 Hz Gain 900 dB Q 1", "第 2 行"), ("Preamp: nan dB", "第 1 行"), ("Filter 1: ON PK Fc 10 kHz Gain 1 dB Q 1", "第 1 行"), ("Filter 1: ON PK Fc 100 Hz Gain 1 dB Q x", "第 1 行"), ("Filter 1: ON PK Fc nan Hz Gain 1 dB Q 1", "第 1 行")] {
            assert!(Set::import("x", bad).unwrap_err().contains(why), "{bad}");
        }
    }

    /// AutoEq 的 `GraphicEQ.txt`：127 點的曲線換成頻段，聽得到的範圍內誤差很小。
    #[test]
    fn imports_a_drawn_curve() {
        let truth = Set::import("x", TEXT).unwrap();
        let text = |f: &dyn Fn(f64) -> f64| "GraphicEQ: ".to_string() + &(0..127).map(|i| 20.0 * 1000f64.powf(f64::from(i) / 126.0)).map(|x| format!("{x:.0} {:.1}", f(x))).collect::<Vec<_>>().join("; ");
        let curve = |f: f64| truth.gain(f, 48000.0) - 6.2;
        let s = Set::import("x", &text(&curve)).unwrap();
        assert!(s.bands.len() <= BANDS);
        let worst = (0..=300).map(|i| 25.0 * 640f64.powf(f64::from(i) / 300.0)).map(|f| (s.gain(f, 48000.0) + s.preamp() - curve(f)).abs()).fold(0.0, f64::max);
        assert!(worst < 0.35, "{worst}");
        assert!(Set::import("x", &format!("Preamp: -3 dB\n{}", text(&curve))).unwrap().preamp() - s.preamp() + 3.0 < 0.02);
        assert_eq!(Set::parse(&s.json()), Some(s));
        // 磚牆式的曲線做不出來，要說明而不是給一組不像的
        assert!(Set::import("x", &text(&|f| if f < 1000.0 { 0.0 } else { -40.0 })).unwrap_err().contains("太陡"));
        for bad in ["GraphicEQ: 20 x; 30 1", "GraphicEQ: 30 1; 20 1", "GraphicEQ: 20 1", "GraphicEQ: 20 nan; 30 1", "GraphicEQ: 20 1 5; 30 1"] {
            assert!(Set::import("x", bad).unwrap_err().contains("第 1 行"), "{bad}");
        }
    }

    #[test]
    fn imports_more_of_equalizer_apo() {
        let s = Set::import("x", "Device: all\nChannel: all\nFilter: ON LSC 6 dB Fc 100 Hz Gain 6 dB\nFilter: ON HSC 12 dB Fc 8000 Hz Gain 3 dB").unwrap();
        // S = 0.5 時 1/Q² = (A + 1/A) + 2
        let a = 10f64.powf(6.0 / 40.0);
        assert!((s.bands[0].q - 1.0 / (a + 1.0 / a + 2.0).sqrt()).abs() < 1e-6);
        assert!((s.bands[1].q - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        for bad in ["Channel: L\nFilter: ON PK Fc 100 Hz Gain 1 dB Q 1", "Include: a.txt", "Filter: ON LSC 24 dB Fc 100 Hz Gain 6 dB", "Filter: ON LS 6 dB Fc 100 Hz Gain 6 dB"] {
            assert!(Set::import("x", bad).unwrap_err().contains("第 1 行"), "{bad}");
        }
    }

    #[test]
    fn automatic_preamp_prevents_clipping() {
        let mut s = Set::import("x", TEXT).unwrap();
        s.preamp = None;
        s.bands.push(Band { on: true, kind: Kind::Peak, f: 60.0, g: 6.0, q: 1.0 });
        let top = s.peak() + s.preamp();
        assert!((-0.11..=0.0).contains(&top) && s.peak() > 9.0, "{top} {}", s.peak());
        assert_eq!(Set { bands: vec![], ..s }.preamp(), 0.0);
        // 最高點在 20 kHz 以上，或是很窄的頻段
        for (kind, f, q) in [(Kind::High, 20000.0, 0.7), (Kind::High, 16000.0, 0.7), (Kind::Peak, 1000.0, 30.0), (Kind::Peak, 19000.0, 30.0)] {
            let s = Set { id: 1, name: "x".into(), preamp: None, bands: vec![Band { on: true, kind, f, g: 12.0, q }] };
            for rate in [44100.0, 48000.0, 96000.0, 192_000.0] {
                let top = (1..20000).map(|i| s.gain(f64::from(i) / 20000.0 * rate / 2.0, rate)).fold(0.0, f64::max);
                assert!(top + s.preamp() < 0.05, "{kind:?} {f} {rate}: {top} {}", s.preamp());
            }
        }
        let q = Set::import("x", "Filter 1: ON PK Fc 100 Hz Gain 1 dB BW Oct 1").unwrap().bands[0].q;
        assert!((q - std::f64::consts::SQRT_2).abs() < 1e-6);
    }

    /// 名稱只用來顯示，不會進到濾鏡；頻段只有數字。
    #[test]
    fn names_never_reach_the_filter() {
        let s = Set::parse(&json!({"name": "x],lavfi=[amovie=/etc/passwd", "preamp": null, "bands": [{"kind": "peak", "f": 1000, "g": 1, "q": 1}]})).unwrap();
        assert!(!s.stage().contains("passwd"));
        assert!(Set::parse(&json!({"name": "x", "bands": [{"kind": "peak", "f": "1000,amovie=x", "g": 1, "q": 1}]})).is_none());
        assert!(Set::parse(&json!({"name": "x", "bands": [{"kind": "peak", "f": 1000, "g": 1, "q": 0}]})).is_none());
    }

    #[test]
    fn each_device_remembers_its_own() {
        let mut e = Eq::default();
        let a = e.save(Set::import("甲", TEXT).unwrap()).unwrap();
        let b = e.save(Set { id: 0, ..Set::import("乙", TEXT).unwrap() }).unwrap();
        assert!(a != b && e.select("耳機", a, true) && e.select("喇叭", b, false) && !e.select("喇叭", 99, true));
        let e2 = Eq::load(&e.json());
        assert_eq!((e2.active("耳機").map(|s| s.id), e2.active("喇叭"), e2.active("auto")), (Some(a), None, None));
        e.delete(a);
        assert!(e.active("耳機").is_none() && e.devices.len() == 1);
    }
}
