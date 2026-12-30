//! 每個輸出裝置各自記住的設定：獨占模式、音量平衡、耳機交叉饋送、音量。等化器自己另外記（`eq.rs`）。
//!
//! 正在用的裝置以播放器和音量平衡目前的值為準；換走時才記下來，換回來時套用。
//! 沒有記過的裝置沿用目前的設定，和以前一樣。
use crate::eq::CROSS;
use crate::loudness::Mode;
use serde_json::{json, Map, Value};

const MAX: usize = 100;
/// 不知道之前多大時，寧可小聲。
const FIRST: f64 = 30.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Out {
    pub exclusive: Option<bool>,
    pub mode: Option<Mode>,
    pub cross: usize,
    /// 用哪一個 SOFA 檔，和 `cross` 只用一種
    pub sofa: Option<i64>,
    /// 換走時的音量；固定音量的裝置記的是固定之前的
    pub volume: Option<f64>,
    /// 擴大機自己調音量，Rondo 一直維持 100%
    pub fixed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outputs(Vec<(String, Out)>);

impl Outputs {
    pub fn load(v: &Value) -> Self {
        Self(v.as_object().into_iter().flatten().take(MAX).map(|(k, v)| (k.clone(), Out {
            exclusive: v["exclusive"].as_bool(),
            mode: v["mode"].as_str().and_then(Mode::parse),
            cross: v["cross"].as_u64().map_or(0, |c| c as usize).min(CROSS.len()),
            sofa: v["sofa"].as_i64(),
            volume: v["volume"].as_f64().filter(|v| (0.0..=100.0).contains(v)),
            fixed: v["fixed"] == true,
        })).collect())
    }

    pub fn json(&self) -> Value {
        Value::Object(self.0.iter().map(|(k, o)| (k.clone(), json!({"exclusive": o.exclusive, "mode": o.mode.map(Mode::name), "cross": o.cross, "sofa": o.sofa, "volume": o.volume, "fixed": o.fixed}))).collect::<Map<_, _>>())
    }

    pub fn get(&self, device: &str) -> Out {
        self.0.iter().find(|o| o.0 == device).map(|o| o.1.clone()).unwrap_or_default()
    }

    /// 從 `old` 換到 `new` 之後的音量。`each`：各裝置記住自己的。
    pub fn volume(&self, old: &str, new: &str, now: f64, each: bool) -> f64 {
        let (from, to) = (self.get(old), self.get(new));
        // 固定的裝置是 100%，不能帶到下一個裝置去
        let free = if from.fixed { from.volume.unwrap_or(FIRST) } else { now };
        if to.fixed { 100.0 } else { to.volume.filter(|_| each).unwrap_or(free) }
    }

    /// 沒有這個 SOFA 檔了。
    pub fn drop_sofa(&mut self, id: i64) {
        self.0.iter_mut().filter(|o| o.1.sofa == Some(id)).for_each(|o| o.1.sofa = None);
    }

    /// 改一個裝置的設定。最近改過的在最後，太多時丟掉最久沒用的。
    pub fn edit(&mut self, device: &str, f: impl FnOnce(&mut Out)) {
        let mut o = self.get(device);
        f(&mut o);
        self.0.retain(|x| x.0 != device);
        self.0.push((device.into(), o));
        if self.0.len() > MAX {
            self.0.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_and_survives_bad_data() {
        let mut o = Outputs::default();
        o.edit("耳機", |x| (x.exclusive, x.mode, x.cross) = (Some(true), Some(Mode::Album), 2));
        o.edit("喇叭", |x| (x.exclusive, x.sofa) = (Some(false), Some(7)));
        assert_eq!(Outputs::load(&o.json()).get("喇叭").sofa, Some(7));
        o.drop_sofa(7);
        assert_eq!(o.get("喇叭").sofa, None);
        assert_eq!(Outputs::load(&o.json()).get("耳機"), o.get("耳機"));
        assert_eq!(o.get("沒看過"), Out::default());
        // 固定 100% 的裝置換到別的，不會突然大聲
        o.edit("擴大機", |x| (x.fixed, x.volume) = (true, Some(35.0)));
        o.edit("耳機", |x| x.volume = Some(20.0));
        let v = |a: &str, b: &str, each| o.volume(a, b, if a == "擴大機" { 100.0 } else { 50.0 }, each);
        assert_eq!([v("喇叭", "擴大機", false), v("擴大機", "喇叭", false), v("擴大機", "喇叭", true)], [100.0, 35.0, 35.0]);
        assert_eq!([v("喇叭", "耳機", false), v("喇叭", "耳機", true), v("擴大機", "耳機", true)], [50.0, 20.0, 20.0]);
        assert_eq!(Outputs::load(&o.json()).get("擴大機"), o.get("擴大機"));
        let bad = Outputs::load(&json!({"a": {"exclusive": 1, "mode": "x", "cross": 99}, "b": null}));
        assert_eq!((bad.get("a"), bad.get("b")), (Out { cross: CROSS.len(), ..Out::default() }, Out::default()));
        (0..200).for_each(|i| o.edit(&i.to_string(), |_| {}));
        assert_eq!((o.0.len(), o.get("喇叭")), (MAX, Out::default()));
    }
}
