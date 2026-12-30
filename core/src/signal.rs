//! 訊號路徑：從檔案到輸出裝置，每一段都只寫 mpv 實際回報的狀態；不知道的就不列。
use serde_json::{json, Map, Value};

/// 解碼後和檔案內容逐位元相同的編碼。
fn lossless(codec: &str) -> bool {
    codec.starts_with("pcm_") || matches!(codec, "flac" | "alac" | "ape" | "wavpack" | "tta" | "tak" | "wmalossless" | "truehd" | "mlp")
}

/// 畫面上的編碼名稱。mpv 說的分得太細，同一種在電腦上播和送到播放機要是同一個字（見 `feed.rs` 的 `name`）。
fn called(codec: &str) -> &str {
    match codec {
        "musepack7" | "musepack8" => "musepack",
        "wmav1" | "wmav2" => "wma",
        "wmapro" => "wma pro",
        "wmavoice" => "wma voice",
        "wmalossless" => "wma lossless",
        c => c,
    }
}

/// 這種取樣格式能完整裝下幾個位元的整數。
fn room(format: &str) -> Option<i64> {
    match format.trim_end_matches('p') {
        "u8" => Some(8),
        "s16" => Some(16),
        "s24" | "float" => Some(24),
        "s32" => Some(32),
        "double" => Some(53),
        _ => None,
    }
}

/// 播放器的狀態（`Player::state`）、音樂庫記的位元數與等化器，整理成一段一段。
///
/// `exact` 是真：送到裝置的和檔案解碼出來的逐位元相同；假：`why` 列出改變聲音的地方；沒有：資料還不夠，不下結論，`missing` 是缺了什麼。
pub fn path(s: &Value, bits: Option<i64>, eq: &Value) -> Value {
    if s["far"].is_object() {
        return far(s);
    }
    let mut steps: Vec<Value> = Vec::new();
    let (mut why, mut missing) = (Vec::new(), Vec::new());
    let out = &s["out"];
    let (file, pcm, dev) = (&out["track"], &out["in"], &out["out"]);
    let codec = file["codec"].as_str();
    if s["idle"] == true || codec.is_none() {
        return Value::Null;
    }
    let codec = codec.unwrap_or_default();
    let mut step = |kind: &str, fields: Value| {
        let mut m = Map::from_iter([("kind".to_string(), json!(kind))]);
        m.extend(fields.as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())));
        steps.push(Value::Object(m));
    };
    let num = |v: &Value, k: &str| v[k].as_i64();
    // SACD 由 Rondo 先換成 PCM 再給 mpv，檔案本身還是 DSD
    let sacd = s["track"]["ext"] == "iso";
    let dsd = codec.starts_with("dsd_") || codec == "dst" || sacd;
    let bits = bits.filter(|b| *b > 0);
    // DTS 有的無損、有的有損，播放核心說的是同一個名字；MKA 讀檔的時候看得出來，無損的才記著位元數
    let lossless = |codec: &str| lossless(codec) || codec == "dts" && s["track"]["ext"] == "mka" && bits.is_some();
    // DSD 的一個位元組是八個取樣，mpv 回報的是位元組的速率
    let rate = num(file, "demux-samplerate").map(|r| if sacd { crate::sacd::RATE } else if dsd { r * 8 } else { r });
    step("file", json!({"codec": if sacd { "sacd" } else { called(codec) }, "rate": rate, "bits": if dsd { Some(1) } else { bits.filter(|_| lossless(codec)) }, "channels": num(file, "demux-channel-count"),
                        "dsd": rate.filter(|_| dsd).map(|r| (r as f64 / 44100.0).round() as i64)}));
    if !pcm.is_null() {
        let detail = json!({"format": pcm["format"], "rate": pcm["samplerate"], "channels": pcm["channel-count"]});
        step(if dsd { "dsd" } else { "decode" }, detail);
    }
    if dsd {
        why.push("dsd");
    } else if !lossless(codec) {
        why.push("lossy");
    }
    let broken = s["broken"] == true;
    if broken {
        step("broken", json!({}));
        missing.push("broken");
    } else {
        if !s["level"].is_null() {
            step("level", s["level"].clone());
            why.push("level");
        }
        if !eq.is_null() {
            step("eq", eq.clone());
            why.push(if eq["off"] == true { "compare" } else { "eq" });
        }
        if !s["sofa"].is_null() {
            step("cross", json!({"name": s["sofa"]["name"], "db": s["sofa"]["db"]}));
            why.push("cross");
        } else if let Some(c) = s["cross"].as_u64().and_then(|n| crate::eq::CROSS.get((n as usize).checked_sub(1)?)) {
            step("cross", json!({"strength": s["cross"], "db": 20.0 * c.2.log10()}));
            why.push("cross");
        }
    }
    match out["volume"].as_f64() {
        Some(100.0) => {}
        Some(v) => {
            step("volume", json!({"percent": v}));
            why.push("volume");
        }
        None => missing.push("volume"),
    }
    if out["mute"] == true {
        step("mute", json!({}));
        why.push("volume");
    }
    if dev.is_null() || pcm.is_null() {
        missing.push("output");
    } else {
        let pair = |k: &str| Some((num(pcm, k)?, num(dev, k)?)).filter(|(a, b)| a != b);
        if let Some((a, b)) = pair("samplerate") {
            step("resample", json!({"from": a, "to": b}));
            why.push("resample");
        }
        if pair("channel-count").is_some() || pcm["channels"] != dev["channels"] {
            step("channels", json!({"from": pcm["channels"], "to": dev["channels"]}));
            why.push("channels");
        }
        // 解碼成 32 位元的可能只有 24 位元有內容，由檔案寫的位元數判斷
        let format = |v: &Value| v["format"].as_str().unwrap_or_default().to_string();
        let need = match format(pcm).trim_end_matches('p') {
            "s32" => bits,
            f => room(f),
        };
        let real = |f: &str| f.starts_with("float") || f.starts_with("double");
        let plain = lossless(codec) && s["level"].is_null() && eq.is_null() && s["cross"].as_i64().unwrap_or(0) == 0 && s["sofa"].is_null();
        match (need, room(&format(dev))) {
            // 檔案本身是浮點，換成整數就不同了
            _ if plain && real(&format(pcm)) && !format(dev).is_empty() && !real(&format(dev)) => why.push("bits"),
            // mpv 把「32 位元的格式、只有 24 位元有效」也回報成 s32，分不出來
            (Some(25..), Some(32)) => missing.push("depth"),
            (Some(a), Some(b)) if a <= b => {}
            (Some(_), Some(_)) => why.push("bits"),
            (None, _) => missing.push("bits"),
            _ => missing.push("format"),
        }
    }
    let ao = out["ao"].as_str();
    if let Some(ao) = ao {
        // Mac 的從輸出的名稱就知道；mpv 搶不到獨占時只給警告，分辨不出來
        let exclusive = match ao {
            "wasapi" => out["exclusive"].as_bool(),
            "coreaudio_exclusive" => Some(true),
            "coreaudio" | "avfoundation" => Some(false),
            _ => None,
        };
        step("mode", json!({"ao": ao, "exclusive": exclusive}));
        match exclusive {
            Some(true) => {}
            Some(false) => why.push(if ao == "wasapi" { "shared" } else { "mac" }),
            None => missing.push("mode"),
        }
    } else {
        missing.push("output");
    }
    if !dev.is_null() {
        // Mac 共用時 mpv 只知道交給系統的格式，不是裝置真正用的
        let real = |k: &str| if matches!(ao, Some("coreaudio" | "avfoundation")) { &Value::Null } else { &dev[k] };
        step("device", json!({"name": s["device_name"], "format": real("format"), "rate": real("samplerate"), "channels": dev["channel-count"]}));
    }
    why.dedup();
    missing.dedup();
    let exact = if why.is_empty() { missing.is_empty().then_some(true) } else { Some(false) };
    json!({"steps": steps, "exact": exact, "why": why, "missing": if exact.is_none() { missing } else { Vec::new() }})
}

/// 送給網路播放機時為什麼不是原檔；原檔直送是空的。
pub fn reason(s: &crate::feed::Sent, part: bool) -> Option<&'static str> {
    Some(match (s.converted, s.codec, s.source) {
        (false, ..) => return None,
        (_, "MP3", _) => "long",
        (_, "DSF", _) => "cue",
        (_, _, "SACD") => "dsd",
        _ if part => "cue",
        (_, _, "DSF" | "DFF") => "dsd",
        (_, _, "FLAC" | "WAV" | "ALAC" | "AIFF" | "MP3") => "inside",
        _ => "format",
    })
}

/// 播到網路播放機：檔案 → 換成什麼 → 送出去的 → 它說收到的。
///
/// 只說到交給播放機為止。之後的升頻、音量是它自己做的，我們不知道，所以 `exact` 一定是空的；
/// `sent` 才是結論：`raw` 原檔直送、`same` 換過但每個取樣相同、`changed` 換過就不一樣了。
/// `differs` 是播放機說的和送去的不同的地方。
fn far(s: &Value) -> Value {
    let (sent, got, t) = (&s["far"]["sent"], &s["far"]["details"], &s["track"]);
    let Some(codec) = sent["codec"].as_str().filter(|_| s["idle"] != true) else { return Value::Null };
    let num = |v: &Value, k: &str| v[k].as_i64().filter(|n| *n > 0);
    // DSD 的取樣率以 44.1 kHz 的倍數稱呼
    let dsd = |codec: &str, rate: Option<i64>| rate.filter(|_| matches!(codec, "DSF" | "DFF" | "SACD")).map(|r| (r as f64 / 44100.0).round() as i64);
    let mut steps: Vec<Value> = Vec::new();
    let mut step = |kind: &str, fields: Value| {
        let mut m = Map::from_iter([("kind".to_string(), json!(kind))]);
        m.extend(fields.as_object().into_iter().flatten().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())));
        steps.push(Value::Object(m));
    };
    let source = sent["source"].as_str().filter(|c| !c.is_empty()).or(t["ext"].as_str()).unwrap_or_default();
    let converted = sent["converted"] == true;
    // 原檔直送時照送出去的寫，它看的是檔案內容，不是標籤
    let from = if converted { t } else { sent };
    step("file", json!({"codec": source.to_lowercase(), "rate": num(from, "rate"), "bits": num(from, "bits").filter(|_| !matches!(source, "AAC" | "MP3" | "Vorbis" | "Opus")), "channels": num(from, "channels"), "dsd": dsd(source, num(from, "rate"))}));
    if converted {
        step("convert", json!({"to": codec, "why": sent["why"], "exact": sent["exact"] == true}));
    }
    let (rate, bits) = (num(sent, "rate"), num(sent, "bits"));
    step("send", json!({"name": s["far"]["name"], "codec": codec.to_lowercase(), "rate": rate, "bits": bits, "channels": num(sent, "channels"), "dsd": dsd(codec, rate)}));
    let mut differs = Vec::new();
    if got["rate"].as_i64().unwrap_or(0) > 0 || got["codec"].as_str().is_some_and(|c| !c.is_empty()) {
        let (r, b) = (num(got, "rate"), num(got, "bits"));
        // DSD 有的說位元組的速率，有的說包成 PCM（DoP）的速率
        let parts: &[i64] = if dsd(codec, rate).is_some() { &[1, 8, 16, 32] } else { &[1] };
        if rate.zip(r).is_some_and(|(a, b)| !parts.iter().any(|p| b * p == a)) {
            differs.push("rate");
        }
        // 說得比較多的可能是它自己補零；比較少就是少了
        if dsd(codec, rate).is_none() && bits.zip(b).is_some_and(|(a, b)| b < a) {
            differs.push("bits");
        }
        step("got", json!({"name": s["far"]["name"], "codec": got["codec"].as_str().filter(|c| !c.is_empty()).map(str::to_lowercase), "rate": r, "bits": b, "kbps": num(got, "bitrate").map(|n| (n as f64 / 1000.0).round() as i64), "differs": differs}));
    }
    let end = match (converted, sent["exact"] == true) {
        (false, _) => "raw",
        (true, true) => "same",
        (true, false) => "changed",
    };
    json!({"steps": steps, "exact": null, "why": [], "missing": [], "sent": end, "to": codec, "name": s["far"]["name"], "differs": differs})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(edit: impl Fn(&mut Value)) -> Value {
        let mut s = json!({"idle": false, "level": null, "broken": false, "device_name": "DAC", "out": {
            "track": {"codec": "flac", "demux-samplerate": 96000, "demux-channel-count": 2}, "volume": 100.0, "mute": false, "exclusive": true, "ao": "wasapi",
            "in": {"samplerate": 96000, "channel-count": 2, "channels": "stereo", "format": "s32"},
            "out": {"samplerate": 96000, "channel-count": 2, "channels": "stereo", "format": "s24"}}});
        edit(&mut s);
        s
    }

    fn kinds(v: &Value) -> Vec<&str> {
        v["steps"].as_array().unwrap().iter().filter_map(|s| s["kind"].as_str()).collect()
    }

    #[test]
    fn untouched_path_is_exact() {
        let v = path(&state(|_| {}), Some(24), &Value::Null);
        assert_eq!((v["exact"].as_bool(), kinds(&v)), (Some(true), vec!["file", "decode", "mode", "device"]));
    }

    #[test]
    fn every_change_is_listed() {
        type Edit = fn(&mut Value);
        let cases: [(&str, &str, Edit); 9] = [
            ("volume", "volume", |s| s["out"]["volume"] = json!(80.0)),
            ("volume", "mute", |s| s["out"]["mute"] = json!(true)),
            ("resample", "resample", |s| s["out"]["out"]["samplerate"] = json!(48000)),
            ("channels", "channels", |s| s["out"]["in"]["channels"] = json!("mono")),
            ("shared", "mode", |s| s["out"]["exclusive"] = json!(false)),
            ("bits", "device", |s| s["out"]["out"]["format"] = json!("s16")),
            ("lossy", "decode", |s| s["out"]["track"]["codec"] = json!("mp3")),
            ("level", "level", |s| s["level"] = json!({"db": -6.0, "by": "track"})),
            ("dsd", "dsd", |s| s["out"]["track"] = json!({"codec": "dsd_lsbf_planar", "demux-samplerate": 352_800})),
        ];
        for (why, kind, edit) in cases {
            let v = path(&state(edit), Some(24), &Value::Null);
            assert!(v["exact"] == false && v["why"].as_array().unwrap().contains(&json!(why)) && kinds(&v).contains(&kind), "{why}：{v}");
        }
        let v = path(&state(|s| s["out"]["track"] = json!({"codec": "dsd_msbf", "demux-samplerate": 352_800})), Some(1), &Value::Null);
        assert_eq!((&v["steps"][0]["rate"], &v["steps"][0]["dsd"]), (&json!(2_822_400), &json!(64)));
        assert_eq!(path(&state(|_| {}), Some(24), &json!({"name": "x"}))["why"], json!(["eq"]));
        assert_eq!(path(&state(|_| {}), Some(24), &json!({"name": "x", "off": true}))["why"], json!(["compare"]));
        assert_eq!(path(&state(|s| s["cross"] = json!(2)), Some(24), &Value::Null)["why"], json!(["cross"]));
        let v = path(&state(|s| s["sofa"] = json!({"name": "我的耳朵", "db": -7.5})), Some(24), &Value::Null);
        assert!(v["why"] == json!(["cross"]) && v["steps"].as_array().unwrap().iter().any(|x| x["kind"] == "cross" && x["name"] == "我的耳朵"), "{v}");
    }

    /// 後來加的格式：名稱固定，無損的才說相同。
    #[test]
    fn newer_kinds_are_named() {
        for (codec, name, same) in [("tak", "tak", true), ("tta", "tta", true), ("wmalossless", "wma lossless", true), ("truehd", "truehd", true), ("musepack7", "musepack", false), ("musepack8", "musepack", false),
                                    ("wmav1", "wma", false), ("wmav2", "wma", false), ("wmapro", "wma pro", false), ("wmavoice", "wma voice", false), ("aac", "aac", false)] {
            let v = path(&state(|s| s["out"]["track"]["codec"] = json!(codec)), Some(24), &Value::Null);
            assert_eq!((&v["steps"][0]["codec"], &v["exact"], &v["steps"][0]["bits"]), (&json!(name), &json!(same), &if same { json!(24) } else { Value::Null }), "{codec}");
        }
    }

    /// DTS 兩種都有：讀檔時看得出是無損的才算，其他檔案裡的一律當有損。
    #[test]
    fn dts_depends_on_the_file() {
        for (ext, bits, same) in [("mka", Some(24), true), ("mka", Some(0), false), ("wav", Some(16), false)] {
            let v = path(&state(|s| (s["out"]["track"]["codec"], s["track"]) = (json!("dts"), json!({"ext": ext}))), bits, &Value::Null);
            assert_eq!((&v["exact"], v["steps"][0]["bits"].is_i64()), (&json!(same), same), "{ext} {bits:?}");
        }
    }

    /// Mac 的輸出名稱不同；共用時的取樣率由系統換算，mpv 說的不是裝置的。
    #[test]
    fn mac_outputs() {
        let v = path(&state(|s| s["out"]["ao"] = json!("coreaudio_exclusive")), Some(24), &Value::Null);
        assert!(v["exact"] == true && v["steps"][2]["exclusive"] == true && v["steps"][3]["rate"] == 96000, "{v}");
        let v = path(&state(|s| s["out"]["ao"] = json!("coreaudio")), Some(24), &Value::Null);
        assert!(v["exact"] == false && v["why"] == json!(["mac"]) && v["steps"][2]["exclusive"] == false, "{v}");
        assert_eq!(v["steps"][3], json!({"kind": "device", "name": "DAC", "channels": 2}));
    }

    /// 少了任何一項實際回報，就不說是原樣，也不補上猜測。
    #[test]
    fn unknown_is_never_exact() {
        for (k, what) in [("volume", "volume"), ("ao", "output"), ("out", "output"), ("in", "output"), ("exclusive", "mode")] {
            let v = path(&state(|s| { s["out"].as_object_mut().unwrap().remove(k); }), Some(24), &Value::Null);
            assert!(v["exact"].is_null() && v["missing"] == json!([what]), "{k}：{v}");
        }
        assert!(path(&state(|s| s["out"]["out"]["format"] = json!("怪")), Some(24), &Value::Null)["exact"].is_null());
        assert!(path(&state(|s| s["broken"] = json!(true)), Some(24), &Value::Null)["exact"].is_null());
        // 不知道檔案是幾位元時，32 位元的內容放進 24 位元就不下結論
        assert!(path(&state(|_| {}), None, &Value::Null)["exact"].is_null());
        // 每一種不下結論的都說得出缺什麼；有結論的不說
        type Edit = fn(&mut Value);
        let cases: [(&str, Option<i64>, Edit); 5] = [("bits", None, |_| {}), ("broken", Some(24), |s| s["broken"] = json!(true)), ("depth", Some(32), |s| s["out"]["out"]["format"] = json!("s32")),
            ("format", Some(24), |s| s["out"]["out"]["format"] = json!("怪")), ("mode", Some(24), |s| s["out"]["ao"] = json!("pipewire"))];
        for (what, bits, edit) in cases {
            let v = path(&state(edit), bits, &Value::Null);
            assert!(v["exact"].is_null() && v["missing"] == json!([what]), "{what}：{v}");
        }
        for v in [path(&state(|_| {}), Some(24), &Value::Null), path(&state(|s| (s["out"]["volume"], s["broken"]) = (json!(50.0), json!(true))), Some(24), &Value::Null)] {
            assert!(!v["exact"].is_null() && v["missing"] == json!([]), "{v}");
        }
        // 32 位元的格式可能只有 24 位元有效；浮點檔案換成整數一定不同
        for bits in [None, Some(32)] {
            assert!(path(&state(|s| s["out"]["out"]["format"] = json!("s32")), bits, &Value::Null)["exact"].is_null());
        }
        assert_eq!(path(&state(|s| s["out"]["out"]["format"] = json!("s32")), Some(24), &Value::Null)["exact"], true);
        let float = |to: &str| path(&state(|s| {
            (s["out"]["track"]["codec"], s["out"]["in"]["format"], s["out"]["out"]["format"]) = (json!("pcm_f32le"), json!("float"), json!(to));
        }), Some(32), &Value::Null);
        assert_eq!((&float("s32")["why"], &float("float")["exact"]), (&json!(["bits"]), &json!(true)));
        assert!(path(&state(|s| s["idle"] = json!(true)), Some(24), &Value::Null).is_null());
        assert!(path(&state(|s| s["out"]["track"] = Value::Null), Some(24), &Value::Null).is_null());
    }

    fn sent_to(edit: impl Fn(&mut Value)) -> Value {
        let mut s = json!({"idle": false, "out": {}, "level": null, "broken": false, "track": {"ext": "flac", "rate": 96000, "bits": 24}, "far": {"name": "U2",
            "sent": {"converted": false, "exact": true, "source": "FLAC", "codec": "FLAC", "rate": 96000, "bits": 24, "channels": 2, "why": null},
            "details": {"codec": "FLAC", "rate": 96000, "bits": 24, "bitrate": 2_900_000, "lossless": true}}});
        edit(&mut s);
        path(&s, Some(24), &Value::Null)
    }

    /// 三種結論分得清，而且都不說「原樣輸出」：播放機之後做什麼我們不知道。
    #[test]
    fn a_player_gets_the_file_or_a_copy() {
        let v = sent_to(|_| {});
        assert_eq!((&v["sent"], kinds(&v), &v["differs"]), (&json!("raw"), vec!["file", "send", "got"], &json!([])));
        let ape = |exact: bool| sent_to(move |s| {
            s["track"] = json!({"ext": "ape", "rate": 44100, "bits": 16});
            s["far"]["sent"] = json!({"converted": true, "exact": exact, "source": "APE", "codec": "WAV", "rate": 44100, "bits": 16, "channels": 2, "why": "format"});
            s["far"]["details"] = json!({"codec": "", "rate": 44100, "bits": 16, "bitrate": 0});
        });
        let v = ape(true);
        assert_eq!((&v["sent"], kinds(&v), &v["steps"][0]["codec"], &v["steps"][1]["why"], &v["steps"][2]["codec"]), (&json!("same"), vec!["file", "convert", "send", "got"], &json!("ape"), &json!("format"), &json!("wav")));
        assert_eq!(ape(false)["sent"], "changed");
        for v in [sent_to(|_| {}), ape(true), ape(false)] {
            assert!(v["exact"].is_null() && v["missing"] == json!([]), "{v}");
        }
    }

    /// 它說的和送去的不同，要看得到；說不出來的不算不同。
    #[test]
    fn what_the_player_says_is_compared() {
        let say = |d: Value| sent_to(move |s| s["far"]["details"] = d.clone());
        assert_eq!(say(json!({"codec": "FLAC", "rate": 48000, "bits": 16}))["differs"], json!(["rate", "bits"]));
        let v = say(json!({"codec": "", "rate": 48000, "bits": 0}));
        assert_eq!((&v["differs"], &v["steps"][2]["differs"], &v["steps"][2]["rate"]), (&json!(["rate"]), &json!(["rate"]), &json!(48000)));
        assert_eq!(say(json!({"codec": "PCM", "rate": 96000, "bits": 32}))["differs"], json!([]));
        for none in [Value::Null, json!({"codec": "", "rate": 0, "bits": 0})] {
            let v = say(none);
            assert_eq!((kinds(&v), &v["differs"]), (vec!["file", "send"], &json!([])));
        }
        let dsd = |rate: i64| sent_to(move |s| {
            s["far"]["sent"] = json!({"converted": false, "exact": true, "source": "DSF", "codec": "DSF", "rate": 5_644_800, "bits": 1, "channels": 2});
            s["far"]["details"] = json!({"codec": "DSD", "rate": rate, "bits": 24});
        });
        assert_eq!((&dsd(5_644_800)["steps"][0]["dsd"], &dsd(5_644_800)["differs"], &dsd(352_800)["differs"], &dsd(176_400)["differs"], &dsd(44100)["differs"]), (&json!(128), &json!([]), &json!([]), &json!([]), &json!(["rate"])));
        // 停著、別人放的歌：沒有可說的
        assert!(sent_to(|s| s["idle"] = json!(true)).is_null() && sent_to(|s| s["far"]["sent"] = Value::Null).is_null());
    }

    #[test]
    fn why_it_is_not_the_original() {
        let s = |source, codec, converted| crate::feed::Sent { converted, exact: true, source, codec, rate: 44100, bits: 16, channels: 2 };
        for (sent, part, want) in [(s("FLAC", "FLAC", false), false, None), (s("FLAC", "WAV", true), true, Some("cue")), (s("APE", "WAV", true), false, Some("format")), (s("", "WAV", true), false, Some("format")), (s("WAV", "WAV", true), false, Some("inside")),
                                   (s("DFF", "WAV", true), false, Some("dsd")), (s("APE", "MP3", true), true, Some("long"))] {
            assert_eq!(reason(&sent, part), want);
        }
    }
}
