#![allow(dead_code)]
//! 攔下 mpv 真正播出來的聲音。用 ALSA 內建的 `file` 寫到一條管道，讀的人照時間慢慢拿，換歌的時機才和真的喇叭一樣。
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

/// 管道自己會先存一段；一格夠大，存的那一段才短
pub const FORM: [&str; 2] = ["--audio-format=double", "--audio-channels=stereo"];
const FRAME: usize = 16;

/// 這個 mpv 能不能攔。
pub fn able(mpv: &Path) -> bool {
    let ok = Command::new(mpv).arg("--ao=help").output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("alsa"));
    if !ok {
        eprintln!("略過：這個 mpv 沒有 ALSA");
    }
    ok
}

pub struct Tap {
    got: Arc<Mutex<Vec<u8>>>,
}

impl Tap {
    /// `hz` 是檔案的取樣率；用兩倍的速度播。
    pub fn new(dir: &Path, mpv: &Path, hz: u32) -> (Self, PathBuf) {
        let (exe, pipe, conf) = (dir.join("mpv.sh"), dir.join("tap"), dir.join("asound.conf"));
        assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        // 設定檔的路徑裡有空白的話，ALSA 會當成好幾個檔案，所以先換到那個資料夾
        fs::write(&conf, format!("pcm.!default {{ type file; slave.pcm \"null\"; file \"{}\"; format \"raw\" }}\npcm.null {{ type null }}\nctl.!default {{ type null }}\n", pipe.display())).unwrap();
        fs::write(&exe, format!("#!/bin/sh\nfor a; do\n  shift\n  if [ \"$a\" = --ao=null ]; then set -- \"$@\" --ao=alsa {}; else set -- \"$@\" \"$a\"; fi\ndone\ncd '{}'\nALSA_CONFIG_PATH=asound.conf exec '{}' \"$@\"\n", FORM.join(" "), dir.display(), mpv.display())).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        // 自己也開著寫的那一端，mpv 重開輸出時才不會讀到結尾
        let mut f = fs::File::options().read(true).write(true).open(&pipe).unwrap();
        let got = Arc::new(Mutex::new(Vec::new()));
        let to = got.clone();
        std::thread::spawn(move || {
            let mut b = vec![0; 2048];
            let (mut next, each) = (Instant::now(), 0.5 / f64::from(hz) / FRAME as f64);
            while let Ok(n) = f.read(&mut b) {
                to.lock().unwrap().extend(&b[..n]);
                next = next.max(Instant::now()) + Duration::from_secs_f64(n as f64 * each);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        });
        (Self { got }, exe)
    }

    /// 播完之後，全部播出來的。
    pub async fn all(&self) -> Vec<f64> {
        let mut last = 0;
        loop {
            sleep(Duration::from_millis(500)).await;
            let n = self.got.lock().unwrap().len();
            if n == last {
                return left(&std::mem::take(&mut *self.got.lock().unwrap()));
            }
            last = n;
        }
    }
}

/// 只看左聲道。
pub fn left(b: &[u8]) -> Vec<f64> {
    b.as_chunks::<FRAME>().0.iter().map(|f| f64::from_le_bytes(f[..8].try_into().unwrap())).collect()
}

/// 播出來的最後一段，是從 `whole` 的第幾個取樣開始、一直到最後；從 `at` 附近找。
pub fn begins(heard: &[f64], whole: &[f64], at: usize) -> Option<i64> {
    (0..12000i64).flat_map(|d| [-d, d]).find(|d| {
        let from = at as i64 + d;
        let Some(want) = usize::try_from(from).ok().and_then(|f| whole.get(f..)).filter(|w| w.len() > 4000 && w.len() <= heard.len()) else { return false };
        let got = &heard[heard.len() - want.len()..];
        // 有損的第一格可能和從頭解的差一點
        want.iter().zip(got).skip(2500).all(|(a, b)| (a - b).abs() < 0.02)
    })
}
