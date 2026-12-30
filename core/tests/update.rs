//! 更新：什麼可以接受、下載與驗證、交給旁邊的程式之後的安裝與退回。金鑰都是當場產生的。
mod common;
use base64::Engine;
use rondo_core::guard;
use rondo_core::library as lib;
use rondo_core::server::{App, Config};
use rondo_core::update::{Channel, Found, Setup, Source, Wait};
use semver::Version;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::time::sleep;

fn b64(s: impl AsRef<[u8]>) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

struct Key {
    public: String,
    pair: minisign::KeyPair,
}

impl Key {
    fn new() -> Self {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        Self { public: b64(pair.pk.to_box().unwrap().to_string()), pair }
    }

    /// 和 `tauri signer sign --app-version` 同樣的寫法。
    fn sign(&self, data: &[u8], version: &str) -> String {
        let note = if version.is_empty() { "timestamp:1\tfile:x.exe".to_string() } else { format!("timestamp:1\tfile:x.exe\tversion:{version}") };
        b64(minisign::sign(Some(&self.pair.pk), &self.pair.sk, data, Some(&note), Some("signature from tauri secret key")).unwrap().to_string())
    }
}

fn setup(key: &Key) -> Setup {
    Setup::parse(&json!({"pubkey": key.public, "stable": "https://up.example/stable.json", "beta": "https://up.example/beta.json", "files": "https://up.example/dl/", "hosts": []}).to_string()).unwrap()
}

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

// ---------- 什麼可以接受 ----------

#[test]
fn no_key_or_address_means_no_updates() {
    let k = Key::new();
    let good = json!({"pubkey": k.public, "stable": "https://a/s.json", "beta": "https://a/b.json", "files": "https://a/dl/"});
    assert!(Setup::parse(&good.to_string()).is_some());
    for (field, bad) in [("pubkey", ""), ("pubkey", "不是金鑰"), ("stable", ""), ("stable", "http://a/s.json"), ("beta", ""), ("files", "http://a/dl/"), ("files", "https://a/dl")] {
        let mut x = good.clone();
        x[field] = json!(bad);
        assert!(Setup::parse(&x.to_string()).is_none(), "{field}={bad}");
    }
    assert!(Setup::parse("").is_none());
}

#[test]
fn only_newer_versions_of_the_same_channel_from_the_right_place() {
    let s = setup(&Key::new());
    let judge = |now: &str, c, to: &str, url: Option<&str>| {
        let url = url.map_or_else(|| Version::parse(to).map(|x| s.file(&x)).unwrap_or_default(), str::to_string);
        s.judge(&v(now), c, &["1.5.0".into()], &Found { version: to.into(), url, signature: String::new(), notes: String::new() })
    };
    use Channel::{Beta, Stable};
    assert_eq!(judge("1.0.0", Stable, "1.0.1", None), Ok(Some(v("1.0.1"))));
    assert_eq!(judge("1.0.0", Beta, "1.0.1", None), Ok(Some(v("1.0.1"))));
    assert_eq!(judge("1.0.0", Beta, "1.1.0-beta.2", None), Ok(Some(v("1.1.0-beta.2"))));
    assert_eq!(judge("1.1.0-beta.2", Stable, "1.1.0", None), Ok(Some(v("1.1.0"))));
    // 舊版、同一版、開不起來過的
    for old in ["1.0.0", "0.9.9", "1.0.0-beta.9", "1.5.0"] {
        assert_eq!(judge("1.0.0", Beta, old, None), Ok(None), "{old}");
    }
    // 從測試版換回正式版，不會降回比較舊的正式版
    assert_eq!(judge("1.1.0-beta.2", Stable, "1.0.9", None), Ok(None));
    // 頻道混用與奇怪的版本
    for (c, x) in [(Stable, "1.1.0-beta.2"), (Beta, "1.1.0-test.1"), (Beta, "1.1.0-beta"), (Beta, "1.1.0-beta.1.x"), (Stable, "1.0.0+9"), (Stable, "一")] {
        assert!(judge("1.0.0", c, x, None).is_err(), "{x}");
    }
    // 來源
    for url in ["https://evil.example/dl/v1.0.1/Rondo_1.0.1_x64-setup.exe", "http://up.example/dl/v1.0.1/Rondo_1.0.1_x64-setup.exe",
                "https://up.example/dl/v1.0.0/Rondo_1.0.0_x64-setup.exe", "https://up.example/dl/../x/v1.0.1/Rondo_1.0.1_x64-setup.exe"] {
        assert!(judge("1.0.0", Stable, "1.0.1", Some(url)).is_err(), "{url}");
    }
}

#[test]
fn signature_covers_the_content_and_the_version() {
    let (k, other, data) = (Key::new(), Key::new(), b"setup".as_slice());
    let sig = k.sign(data, "1.2.0");
    assert_eq!(guard::verify(&k.public, &sig, data, &v("1.2.0")), Ok(()));
    let no = |sig: &str, data: &[u8], to: &str| assert!(guard::verify(&k.public, sig, data, &v(to)).is_err());
    no(&sig, b"setuq", "1.2.0"); // 改過
    no(&sig, b"setu", "1.2.0"); // 截斷
    no(&sig, data, "1.3.0"); // 舊檔案冒充新版
    no(&k.sign(data, ""), data, "1.2.0"); // 沒寫版本
    no(&other.sign(data, "1.2.0"), data, "1.2.0"); // 別的金鑰
    no("", data, "1.2.0");
    // 改掉簽章裡的版本，簽章就不成立
    let text = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(&sig).unwrap()).unwrap();
    no(&b64(text.replace("version:1.2.0", "version:1.3.0")), data, "1.3.0");
}

// ---------- 安裝與退回 ----------

const EXE: &str = "rondo.exe";

struct Place {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    data: PathBuf,
    key: Key,
}

impl Place {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, data) = (tmp.path().join("程式 夾"), tmp.path().join("使用者 許/資料"));
        fs::create_dir_all(dir.join("mpv")).unwrap();
        fs::create_dir_all(data.join("update")).unwrap();
        fs::copy(fake(), dir.join(EXE)).unwrap();
        fs::write(dir.join("mpv/version"), "1.0.0 ok").unwrap();
        fs::write(dir.join("我的檔案"), "別動").unwrap();
        let db = lib::open(&data.join("library.db")).unwrap();
        lib::kv_set(&db, "a", &json!("原本的")).unwrap();
        Self { _tmp: tmp, dir, data, key: Key::new() }
    }

    /// 假的安裝檔：裝好之後新版的行為是 `act`，安裝檔自己的結束碼是 `code`。
    fn setup(&self, act: &str, code: i32) -> Vec<u8> {
        let mut x = fs::read(fake()).unwrap();
        let what = json!({"dir": self.dir, "version": format!("2.0.0 {act}"), "code": code}).to_string();
        x.extend(what.as_bytes());
        x.extend((what.len() as u32).to_le_bytes());
        x.extend(b"SETUP");
        x
    }

    fn put(&self, setup: &[u8]) {
        let f = self.data.join("update/setup.exe");
        fs::write(&f, setup).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::PermissionsExt::set_mode(&mut fs::metadata(&f).unwrap().permissions(), 0o755);
        #[cfg(unix)]
        fs::set_permissions(&f, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }

    fn job(&self, signature: &str) -> Value {
        json!({"phase": "wait", "from": "1.0.0", "to": "2.0.0", "signature": signature, "at": 7, "args": ["--data", self.data], "data": self.data,
               "dir": self.dir, "exe": EXE, "backup": self.data.join("backups/update/1.0.0-7")})
    }

    fn run(&self, args: &[&str]) {
        assert!(Command::new(self.dir.join(EXE)).args(args).env("RONDO_TEST_KEY", &self.key.public).status().unwrap().success());
    }

    fn update(&self, setup: &[u8], signature: &str) -> Value {
        self.put(setup);
        self.run(&["--begin", &self.job(signature).to_string(), self.data.join("update").to_str().unwrap()]);
        self.done()
    }

    /// 等旁邊的程式做完，回傳結果。
    fn done(&self) -> Value {
        let end = Instant::now() + Duration::from_secs(40);
        let home = self.data.join("update");
        while !home.join("result.json").exists() || home.join("job.json").exists() {
            assert!(Instant::now() < end, "更新沒有結束");
            std::thread::sleep(Duration::from_millis(50));
        }
        let r = guard::result(&self.data).unwrap();
        // 退回時還會再開一次舊版，電腦忙的時候要等久一點
        while r["back"] == true && self.starts().last().is_none_or(|x| x != "1.0.0 Normal") {
            assert!(Instant::now() < end, "舊版沒有再打開：{:?}", self.starts());
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(500)); // 不該再開的也看得到
        r
    }

    fn version(&self) -> String {
        fs::read_to_string(self.dir.join("mpv/version")).unwrap()
    }

    fn starts(&self) -> Vec<String> {
        fs::read_to_string(self.data.join("starts")).unwrap_or_default().lines().map(str::to_string).collect()
    }

    fn value(&self, at: &str) -> Value {
        lib::kv_get(&rusqlite::Connection::open(self.data.join(at).join("library.db")).unwrap(), "a").unwrap()
    }

    /// 完全是更新前的樣子，換下來的資料也還在。
    fn went_back(&self) {
        assert_eq!(self.version(), "1.0.0 ok");
        assert_eq!(self.value(""), "原本的");
        let db = lib::open(&self.data.join("library.db")).unwrap();
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), lib::VERSION);
        assert_eq!(self.value("backups/update/1.0.0-7"), "原本的");
        assert!(self.data.join("backups/update/2.0.0-7/library.db").exists());
        assert_eq!(guard::failed(&self.data), ["2.0.0"]);
        assert_eq!(self.starts().last().unwrap(), "1.0.0 Normal");
        assert_eq!(fs::read_to_string(self.dir.join("我的檔案")).unwrap(), "別動");
        assert!(!self.data.join("update/old").exists() && !self.data.join("update/setup.exe").exists());
    }
}

/// `cargo test` 會一起編譯 examples。測試執行檔放在多深的地方，各版 cargo 不同，所以往上找。
fn fake() -> PathBuf {
    let name = if cfg!(windows) { "fake_app.exe" } else { "fake_app" };
    let me = std::env::current_exe().unwrap();
    me.ancestors().map(|d| d.join("examples").join(name)).find(|f| f.is_file()).expect("先執行 cargo build --examples")
}

#[test]
fn installs_and_opens_the_new_version() {
    let p = Place::new();
    let s = p.setup("ok", 0);
    let r = p.update(&s, &p.key.sign(&s, "2.0.0"));
    assert_eq!((&r["ok"], &r["to"]), (&json!(true), &json!("2.0.0")));
    assert_eq!(p.version(), "2.0.0 ok");
    assert_eq!(p.starts(), ["2.0.0 Trial"]);
    assert_eq!(p.value("backups/update/1.0.0-7"), "原本的");
    assert!(guard::failed(&p.data).is_empty());
    guard::tidy(&p.data);
    assert_eq!(fs::read_dir(p.data.join("update")).unwrap().count(), 1, "只留下鎖");
}

#[test]
fn goes_back_when_the_new_version_crashes() {
    let p = Place::new();
    let s = p.setup("crash", 0);
    let r = p.update(&s, &p.key.sign(&s, "2.0.0"));
    assert_eq!((&r["ok"], &r["back"]), (&json!(false), &json!(true)));
    p.went_back();
    assert_eq!(p.starts(), ["2.0.0 Trial", "2.0.0 Trial", "1.0.0 Normal"], "最多試兩次");
    assert_eq!(p.value("backups/update/2.0.0-7"), "新版改過", "新版寫過的也沒有丟掉");
}

#[test]
fn goes_back_when_the_new_version_hangs() {
    let p = Place::new();
    let s = p.setup("hang", 0);
    p.update(&s, &p.key.sign(&s, "2.0.0"));
    p.went_back();
    assert_eq!(p.starts(), ["2.0.0 Trial", "1.0.0 Normal"]);
}

#[test]
fn goes_back_when_the_installer_fails_halfway() {
    let p = Place::new();
    let s = p.setup("ok", 2);
    p.update(&s, &p.key.sign(&s, "2.0.0"));
    p.went_back();
    assert_eq!(p.starts(), ["1.0.0 Normal"]);
}

#[test]
fn never_runs_a_file_that_does_not_match() {
    for (why, change) in [("改過", 1), ("截斷", 2), ("版本", 3)] {
        let p = Place::new();
        let mut s = p.setup("ok", 0);
        let sig = p.key.sign(&s, if change == 3 { "1.9.0" } else { "2.0.0" });
        match change {
            1 => *s.last_mut().unwrap() ^= 1,
            2 => s.truncate(s.len() / 2),
            _ => {}
        }
        let r = p.update(&s, &sig);
        assert_eq!((&r["ok"], &r["back"]), (&json!(false), &json!(false)), "{why}");
        assert!(r["error"].as_str().unwrap().contains("簽章"), "{r}");
        assert_eq!(p.version(), "1.0.0 ok");
        assert_eq!(p.starts(), ["1.0.0 Normal"], "舊版要再打開");
        assert!(guard::failed(&p.data).is_empty(), "檔案不對不是這一版的問題，之後還能再下載");
    }
}

/// 斷電後再開 Rondo：旁邊的程式已經不在，由這次啟動叫它接著做。
#[test]
fn continues_after_a_power_cut() {
    for (phase, tries, starts) in [("install", 0, 2), ("back", 0, 2), ("trial", 2, 2), ("trial", 1, 3)] {
        let p = Place::new();
        // 做到這一步時已經有的東西
        let update = p.data.join("update");
        rondo_core::snapshot::save(&p.data, &p.data.join("backups/update/1.0.0-7")).unwrap();
        fs::create_dir_all(update.join("old/mpv")).unwrap();
        fs::copy(p.dir.join("mpv/version"), update.join("old/mpv/version")).unwrap();
        fs::copy(fake(), update.join(if cfg!(windows) { "rondo-guard.exe" } else { "rondo-guard" })).unwrap();
        fs::write(p.dir.join("mpv/version"), "2.0.0 crash").unwrap();
        let mut j = p.job("");
        (j["phase"], j["tries"]) = (json!(phase), json!(tries));
        fs::write(update.join("job.json"), j.to_string()).unwrap();
        p.run(&["--data", p.data.to_str().unwrap()]);
        p.done();
        p.went_back();
        assert_eq!(p.starts()[0], "2.0.0 Leave");
        assert_eq!(p.starts().len(), starts, "{phase} {tries}：{:?}", p.starts());
    }
}

// ---------- 伺服器 ----------

struct Fake {
    found: Found,
    data: Vec<u8>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Source for Fake {
    fn check<'a>(&'a self, feed: &'a str) -> Wait<'a, Option<Found>> {
        self.asked.lock().unwrap().push(feed.into());
        Box::pin(async { Ok(Some(self.found.clone())) })
    }

    fn fetch<'a>(&'a self, step: &'a (dyn Fn(u64, Option<u64>) -> bool + Send + Sync)) -> Wait<'a, Vec<u8>> {
        Box::pin(async { if step(self.data.len() as u64, None) { Ok(self.data.clone()) } else { Err("太大".into()) } })
    }
}

struct Rig {
    app: Arc<App>,
    url: String,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

impl Rig {
    async fn new(p: &Place) -> Option<Self> {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let c = Config { data: p.data.clone(), mpv: common::mpv()?, null_audio: true, idle_exit: None, web: Arc::new(rondo_core::ext::net::Nowhere), remote_port: 0 };
        let app = App::start(c, port).await.unwrap();
        let me = app.clone();
        Some(Self { app, url: format!("http://127.0.0.1:{port}/api/"), task: tokio::spawn(async move { me.run(l).await }) })
    }

    fn attach(&self, p: &Place, version: &str, data: Vec<u8>, signature: String) -> Arc<Mutex<Vec<String>>> {
        let (s, asked) = (setup(&p.key), Arc::default());
        let found = Found { version: version.into(), url: s.file(&v(version)), signature, notes: "修正".into() };
        self.app.updates(s, v("1.0.0"), Box::new(Fake { found, data, asked: Arc::clone(&asked) }), p.dir.join(EXE), vec!["--data".into(), p.data.to_str().unwrap().into()]);
        asked
    }

    async fn send(&self, path: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}{path}", self.url);
        tokio::task::spawn_blocking(move || {
            let a: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).build().into();
            let mut r = match body {
                Some(b) => a.post(&url).header("Content-Type", "application/json").send(b.to_string()),
                None => a.get(&url).call(),
            }.unwrap();
            (r.status().as_u16(), serde_json::from_str(&r.body_mut().read_to_string().unwrap()).unwrap_or(Value::Null))
        }).await.unwrap()
    }

    async fn view(&self) -> Value {
        self.send("update", None).await.1
    }

    async fn phase(&self, want: &str) -> Value {
        for _ in 0..400 {
            let v = self.view().await;
            if v["phase"] == want && (want != "found" || v["done"] == 0 || !v["error"].is_null()) {
                return v;
            }
            sleep(Duration::from_millis(25)).await;
        }
        panic!("等不到 {want}：{}", self.view().await);
    }
}

#[tokio::test]
async fn without_a_key_there_is_nothing_to_update() {
    let p = Place::new();
    let Some(r) = Rig::new(&p).await else { return };
    let s = r.view().await;
    assert_eq!((&s["on"], &s["channel"], &s["auto"]), (&json!(false), &json!("stable"), &json!(true)));
    for what in ["check", "get", "go"] {
        assert!(r.send("update", Some(json!({"do": what}))).await.0 >= 400, "{what}");
    }
    assert_eq!(r.view().await["phase"], "idle");
    r.app.quit();
    r.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn downloads_only_when_asked_and_refuses_bad_files() {
    let p = Place::new();
    let Some(r) = Rig::new(&p).await else { return };
    let (good, setup) = (p.setup("ok", 0), p.data.join("update/setup.exe"));
    let asked = r.attach(&p, "2.0.0", good[..good.len() / 2].to_vec(), p.key.sign(&good, "2.0.0"));
    assert_eq!(r.send("update", Some(json!({"do": "get"}))).await.0, 409, "還沒檢查");
    assert_eq!(r.send("update", Some(json!({"do": "check"}))).await.0, 200);
    let s = r.phase("found").await;
    assert_eq!((&s["version"], &s["notes"]), (&json!("2.0.0"), &json!("修正")));
    assert!(!setup.exists(), "按了才下載");
    r.send("update", Some(json!({"do": "get"}))).await;
    let mut s = r.view().await;
    for _ in 0..400 {
        if !s["error"].is_null() { break }
        sleep(Duration::from_millis(25)).await;
        s = r.view().await;
    }
    assert_eq!((&s["phase"], &s["error"]), (&json!("found"), &json!("簽章不符")));
    assert!(!setup.exists());
    assert_eq!(r.send("update", Some(json!({"do": "go"}))).await.0, 409);
    // 換頻道：問另一個網址，設定留著
    assert_eq!(r.send("update", Some(json!({"channel": "nightly"}))).await.0, 400);
    r.send("update", Some(json!({"channel": "beta", "auto": false}))).await;
    let s = r.view().await;
    assert_eq!((&s["phase"], &s["channel"], &s["auto"]), (&json!("idle"), &json!("beta"), &json!(false)));
    r.send("update", Some(json!({"do": "check"}))).await;
    assert_eq!(*asked.lock().unwrap(), ["https://up.example/stable.json", "https://up.example/beta.json"]);
    r.app.quit();
    r.task.await.unwrap().unwrap();
}

/// 手機聽到一半、正在備份時，更新都不能把程式關掉。
#[tokio::test]
async fn does_not_cut_off_a_phone_or_a_backup() {
    let p = Place::new();
    let Some(r) = Rig::new(&p).await else { return };
    r.send("remote", Some(json!({"on": true}))).await;
    let port = r.send("remote", None).await.1["port"].clone();
    let code = r.send("remote/invite", Some(json!({}))).await.1["code"].clone();
    let (cookie, push) = tokio::task::spawn_blocking(move || {
        let r = ureq::post(format!("http://127.0.0.1:{port}/pair")).header("Content-Type", "application/json").send(json!({"code": code}).to_string()).unwrap();
        (r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string(), format!("http://127.0.0.1:{port}/api/zone"))
    }).await.unwrap();
    let id = r.send("remote", None).await.1["phones"][0]["id"].clone();
    assert_eq!(r.send("remote/allow", Some(json!({"id": id, "play": true}))).await.0, 200);
    let say = |playing: bool| {
        let (cookie, push) = (cookie.clone(), push.clone());
        tokio::task::spawn_blocking(move || {
            let b = json!({"rev": 0, "ids": [1], "index": 0, "playing": playing, "dur": 200.0});
            assert_eq!(ureq::post(push).header("Cookie", cookie).header("Content-Type", "application/json").send(b.to_string()).unwrap().status(), 200);
        })
    };
    say(true).await.unwrap();

    let s = p.setup("ok", 0);
    let sig = p.key.sign(&s, "2.0.0");
    r.attach(&p, "2.0.0", s, sig);
    r.send("update", Some(json!({"do": "check"}))).await;
    r.send("update", Some(json!({"do": "get"}))).await;
    r.phase("ready").await;
    sleep(Duration::from_millis(500)).await;
    assert_eq!(r.view().await["phase"], "ready", "手機在聽，等使用者按");

    say(false).await.unwrap();
    let job = r.app.busy();
    let (code, why) = r.send("update", Some(json!({"do": "go"}))).await;
    assert_eq!(code, 409, "{why}");
    drop(job);
    assert_eq!(r.send("update", Some(json!({"do": "go"}))).await.0, 200);
    r.task.await.unwrap().unwrap();
}

#[tokio::test]
async fn waits_for_the_user_while_playing_then_keeps_the_position() {
    let p = Place::new();
    let music = p.data.with_file_name("音樂");
    if common::has_ffmpeg() {
        for n in 1..=3 {
            common::make(&music.join(format!("{n}.flac")), 30.0, 440, &[]);
        }
    }
    let Some(r) = Rig::new(&p).await else { return };
    r.send("folders", Some(json!({"folders": [music]}))).await;
    let mut ids = Value::Null;
    for _ in 0..400 {
        ids = r.send("ids?kind=all", None).await.1;
        if ids.as_array().is_some_and(|a| a.len() == 3) && !r.app.scanning() { break }
        sleep(Duration::from_millis(25)).await;
    }
    r.send("do/play", Some(json!({"ids": ids, "start": ids[1]}))).await;
    for _ in 0..200 {
        if r.app.player.position().1 > 0.0 { break }
        sleep(Duration::from_millis(25)).await;
    }
    r.send("do/seek", Some(json!({"to": 12.0}))).await;
    let s = p.setup("ok", 0);
    let sig = p.key.sign(&s, "2.0.0");
    r.attach(&p, "2.0.0", s, sig);
    r.send("update", Some(json!({"do": "check"}))).await;
    r.send("update", Some(json!({"do": "get"}))).await;
    r.phase("ready").await;
    sleep(Duration::from_secs(1)).await;
    assert!(r.app.player.playing(), "播放中不會自己重開");
    assert_eq!(r.send("update", Some(json!({"do": "go"}))).await.0, 200);
    r.task.await.unwrap().unwrap();
    assert!(!r.app.player.playing());
    drop(r.app);
    // 測試程式自己還沒結束，旁邊的程式等不到，什麼都不會動；這裡只看重開之後接不接得上
    let Some(r) = Rig::new(&p).await else { return };
    let (track, pos) = (r.app.player.queue(), r.app.player.position().0);
    assert_eq!((track.0.len(), track.1), (3, 1));
    assert!((12.0..16.0).contains(&pos), "{pos}");
    assert!(!r.app.player.playing(), "不會自己出聲");
    r.send("do/toggle", Some(json!({}))).await;
    for _ in 0..200 {
        if r.app.player.playing() && r.app.player.position().0 > pos + 0.3 { break }
        sleep(Duration::from_millis(25)).await;
    }
    let after = r.app.player.position().0;
    assert!((pos + 0.3..pos + 3.0).contains(&after), "{after}");
    // 只接一次：換到下一首從頭開始
    r.send("do/next", Some(json!({}))).await;
    sleep(Duration::from_millis(600)).await;
    assert!(r.app.player.position().0 < 3.0);
    r.app.quit();
    r.task.await.unwrap().unwrap();
}

/// 使用者裝好之後，不該有這個路徑以外的東西被當成程式的一部分。
#[test]
fn tells_when_the_folder_is_not_writable() {
    let p = Place::new();
    assert!(guard::writable(&p.dir));
    assert!(!guard::writable(Path::new("/沒有這個資料夾")));
}

/// 開啟後三十秒內就下載好、等使用者按的安裝檔，不能被啟動後的整理刪掉。
#[tokio::test]
async fn tidying_keeps_a_waiting_setup() {
    let p = Place::new();
    let Some(r) = Rig::new(&p).await else { return };
    let s = p.setup("ok", 0);
    let sig = p.key.sign(&s, "2.0.0");
    r.attach(&p, "2.0.0", s, sig);
    let job = r.app.busy();
    r.send("update", Some(json!({"do": "check"}))).await;
    r.send("update", Some(json!({"do": "get"}))).await;
    r.phase("ready").await;
    r.app.up_tidy();
    let there = p.data.join("update/setup.exe").exists();
    drop(job);
    r.app.quit();
    r.task.await.unwrap().unwrap();
    assert!(there);
}
