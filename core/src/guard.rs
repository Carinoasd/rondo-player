//! 更新時留在旁邊的程式：等 Rondo 正常關閉，備份、安裝、開啟新版，開不起來就換回舊版與更新前的資料。
//!
//! 執行的是舊版自己的複本，所以新版壞到什麼程度都換得回來。每一步先寫進 `job.json` 才動手，
//! 中途斷電時由下次登入（RunOnce）或下次開啟接著做。新版最多試開兩次，不會一直重試。
use crate::snapshot;
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, String>;

/// 安裝檔放進安裝資料夾的東西；使用者自己放的檔案不在內，不會動到。
pub const PROGRAM: [&str; 5] = ["rondo.exe", "rondo-tool.exe", "uninstall.exe", "mpv", "licenses"];
const TRIES: i64 = 2;
/// 留幾份更新前的備份
const KEEP: usize = 3;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ---------- 簽章 ----------

/// 檔案必須是這把金鑰簽的，而且簽的時候寫的就是這個版本。版本在簽章保護的範圍內，舊檔案不能冒充新版。
pub fn verify(key: &str, signature: &str, data: &[u8], version: &Version) -> Result<()> {
    let key = PublicKey::decode(&unwrap64(key)?).map_err(|e| format!("公鑰不正確：{e}"))?;
    let sig = Signature::decode(&unwrap64(signature)?).map_err(|e| format!("簽章不正確：{e}"))?;
    key.verify(data, &sig, true).map_err(|_| "簽章不符")?;
    let signed = sig.trusted_comment().split('\t').find_map(|f| f.strip_prefix("version:")).ok_or("簽章沒有寫版本")?;
    if Version::parse(signed).ok().as_ref() != Some(version) {
        return Err(format!("簽章是 {signed} 的，不是 {version}"));
    }
    Ok(())
}

pub fn key_ok(key: &str) -> bool {
    unwrap64(key).is_ok_and(|k| PublicKey::decode(&k).is_ok())
}

/// Tauri 的公鑰與簽章都是整個檔案再包一層 base64。
fn unwrap64(s: &str) -> Result<String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(s.trim()).ok().and_then(|b| String::from_utf8(b).ok()).ok_or_else(|| "不是 Tauri 的格式".into())
}

// ---------- 工作內容 ----------

pub struct Job {
    home: PathBuf,
    v: Value,
}

impl Job {
    pub fn new(home: &Path, v: Value) -> Self {
        Self { home: home.into(), v }
    }

    pub fn load(home: &Path) -> Option<Self> {
        let v: Value = serde_json::from_slice(&fs::read(home.join("job.json")).ok()?).ok()?;
        v.is_object().then(|| Self::new(home, v))
    }

    /// 先寫好新的再換名字，斷電也不會只剩半份。
    pub fn save(&self) -> Result<()> {
        write(&self.home.join("job.json"), &self.v)
    }

    pub fn phase(&self) -> &str {
        self.v["phase"].as_str().unwrap_or_default()
    }

    pub fn to(&self) -> &str {
        self.s("to")
    }

    fn s(&self, k: &str) -> &str {
        self.v[k].as_str().unwrap_or_default()
    }

    fn path(&self, k: &str) -> PathBuf {
        self.s(k).into()
    }

    fn step(&mut self, phase: &str) -> Result<()> {
        self.v["phase"] = json!(phase);
        self.save()
    }
}

fn write(to: &Path, v: &Value) -> Result<()> {
    use std::io::Write;
    let tmp = to.with_extension("tmp");
    let mut f = fs::File::create(&tmp).map_err(err)?;
    f.write_all(v.to_string().as_bytes()).and_then(|_| f.sync_all()).map_err(err)?;
    drop(f);
    fs::rename(&tmp, to).map_err(err)
}

fn read(p: &Path) -> Value {
    fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// 同時只有一個在做；程式不論怎麼結束，系統都會放開。
fn lock(home: &Path) -> Option<fs::File> {
    let f = fs::File::options().create(true).truncate(false).write(true).open(home.join("lock")).ok()?;
    f.try_lock().ok()?;
    Some(f)
}

// ---------- 主程式這邊 ----------

/// 開啟 Rondo 時先看更新做到哪裡。
#[derive(Debug, PartialEq)]
pub enum Start {
    /// 沒有更新，照常開啟
    Normal,
    /// 剛更新完，開得起來才算數
    Trial,
    /// 正在更新，或上次更新沒做完、已經交給旁邊的程式接手：這次先不要開
    Leave,
}

pub fn on_start(data: &Path, version: &str) -> Start {
    let home = data.join("update");
    let Some(job) = Job::load(&home) else { return Start::Normal };
    let busy = lock(&home).is_none();
    if busy && job.phase() == "trial" && job.to() == version {
        return Start::Trial;
    }
    if busy {
        return Start::Leave;
    }
    match launch(&home) {
        Ok(()) => Start::Leave,
        Err(e) => {
            // 接不下去時至少讓使用者開得起來
            crate::log(&format!("更新沒做完，也接不下去：{e}"));
            let _ = fs::remove_file(home.join("job.json"));
            Start::Normal
        }
    }
}

const GUARD: &str = if cfg!(windows) { "rondo-guard.exe" } else { "rondo-guard" };

/// 開始更新：放好自己的複本再叫它起來。之後主程式要正常結束，它才會動手。
pub fn begin(job: &Job, exe: &Path) -> Result<()> {
    fs::create_dir_all(&job.home).map_err(err)?;
    let g = job.home.join(GUARD);
    let _ = fs::remove_file(&g);
    fs::copy(exe, &g).map_err(|e| format!("無法準備更新：{e}"))?;
    job.save()?;
    launch(&job.home).inspect_err(|_| drop(fs::remove_file(job.home.join("job.json"))))
}

fn launch(home: &Path) -> Result<()> {
    let mut c = Command::new(home.join(GUARD)).arg("--guard").arg(home).current_dir(home)
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(err)?;
    // 這條管線一直開到主程式結束，對方讀到結尾就知道可以動手
    std::mem::forget(c.stdin.take());
    Ok(())
}

/// 不能安裝在這個資料夾，或寫不進去時，先講清楚，不要關掉之後才失敗。
pub fn writable(dir: &Path) -> bool {
    let f = dir.join(format!(".rondo-{}", std::process::id()));
    let ok = fs::write(&f, b"").is_ok();
    let _ = fs::remove_file(f);
    ok
}

/// 新版確定能用了。
pub fn alive(data: &Path, version: &str) {
    let _ = fs::write(data.join("update").join("alive"), version);
}

/// 上次更新的結果，讀過就清掉。
pub fn result(data: &Path) -> Option<Value> {
    let f = data.join("update").join("result.json");
    let v = read(&f);
    let _ = fs::remove_file(f);
    v.is_object().then_some(v)
}

/// 開不起來過的版本，不再提供。
pub fn failed(data: &Path) -> Vec<String> {
    read(&data.join("update").join("failed.json")).as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect()
}

/// 清掉用完的安裝檔與舊程式；有更新在進行時不動。
pub fn tidy(data: &Path) {
    let home = data.join("update");
    if !home.exists() || home.join("job.json").exists() {
        return;
    }
    let Some(_one) = lock(&home) else { return };
    clean(&home);
    let _ = fs::remove_file(home.join(GUARD));
}

fn clean(home: &Path) {
    let _ = fs::remove_dir_all(home.join("old"));
    for f in ["setup.exe", "alive"] {
        let _ = fs::remove_file(home.join(f));
    }
}

// ---------- 旁邊的程式這邊 ----------

pub struct Limits {
    /// 等主程式關閉、等安裝、等新版開好
    pub close: Duration,
    pub install: Duration,
    pub open: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self { close: Duration::from_secs(90), install: Duration::from_secs(600), open: Duration::from_secs(180) }
    }
}

/// `rondo-guard --guard <資料夾>`。`key` 是編在程式裡的公鑰。
pub fn run(home: &Path, key: &str, limits: &Limits) -> Result<()> {
    let _one = lock(home).ok_or("已經有一個在更新")?;
    let mut job = Job::load(home).ok_or("沒有更新要做")?;
    if !closed(limits.close) {
        // 主程式還在，什麼都還沒動
        return finish(&job, Some("Rondo 沒有關閉"), false);
    }
    let r = match job.phase() {
        "wait" => fresh(&mut job, key, limits),
        "trial" => trial(&mut job, limits),
        // 裝到一半或退到一半，不知道裝了多少，一律退回
        _ => Err("更新中斷".into()),
    };
    let Err(why) = r else { return finish(&job, None, false) };
    if job.phase() == "wait" {
        // 還沒開始安裝，程式與資料都沒動
        finish(&job, Some(&why), false)?;
        return open(&job).map(drop);
    }
    crate::log(&format!("更新到 {} 失敗，退回 {}：{why}", job.to(), job.s("from")));
    if job.phase() != "back" {
        job.v["why"] = json!(why);
    }
    job.step("back")?;
    back(&job)?;
    let why = job.s("why").to_string();
    finish(&job, Some(&why), true)?;
    open(&job).map(drop)
}

fn closed(limit: Duration) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        let _ = tx.send(());
    });
    rx.recv_timeout(limit).is_ok()
}

fn fresh(job: &mut Job, key: &str, limits: &Limits) -> Result<()> {
    let (dir, home) = (job.path("dir"), job.home.clone());
    let setup = Held::open(&home.join("setup.exe"))?;
    let (from, to) = (Version::parse(job.s("from")).map_err(err)?, Version::parse(job.to()).map_err(err)?);
    if to <= from {
        return Err("不是比較新的版本".into());
    }
    verify(key, job.s("signature"), &setup.data, &to)?;
    snapshot::save(&job.path("data"), &job.path("backup")).map_err(|e| format!("備份資料失敗：{e}"))?;
    let old = home.join("old");
    let _ = fs::remove_dir_all(&old);
    PROGRAM.iter().try_for_each(|n| copy_all(&dir.join(n), &old.join(n))).map_err(|e| format!("備份程式失敗：{e}"))?;
    if !old.join(job.s("exe")).exists() {
        return Err("找不到現在的程式".into());
    }
    job.v["shown"] = json!(sys::version());
    job.step("install")?;
    sys::at_login(Some((&home.join(GUARD), &home)));
    let mut c = Command::new(home.join("setup.exe")).args(["/P", "/UPDATE"]).current_dir(&home).stdin(Stdio::null()).spawn().map_err(|e| format!("安裝檔無法執行：{e}"))?;
    match wait(&mut c, limits.install) {
        Some(0) => {}
        Some(n) => return Err(format!("安裝失敗：{n}")),
        None => return Err("安裝太久沒有完成".into()),
    }
    drop(setup);
    job.step("trial")?;
    trial(job, limits)
}

/// 開啟新版，等它說自己好了。
fn trial(job: &mut Job, limits: &Limits) -> Result<()> {
    let alive = job.home.join("alive");
    let _ = fs::remove_file(&alive);
    let ok = || fs::read_to_string(&alive).is_ok_and(|v| v == job.to());
    let mut why = "新版無法啟動".to_string();
    loop {
        let n = Job::load(&job.home).and_then(|j| j.v["tries"].as_i64()).unwrap_or(0);
        if n >= TRIES {
            return Err(why);
        }
        write(&job.home.join("job.json"), &{ let mut v = job.v.clone(); v["tries"] = json!(n + 1); v })?;
        let mut c = match open(job) {
            Ok(c) => c,
            Err(e) => { why = format!("新版無法啟動：{e}"); continue }
        };
        let (end, mut gone) = (Instant::now() + limits.open, None);
        loop {
            if ok() {
                return Ok(());
            }
            if gone.is_none() {
                gone = c.try_wait().ok().flatten().map(|s| { why = format!("新版啟動後就結束了：{}", s.code().unwrap_or(-1)); Instant::now() });
            }
            // 使用者剛好也開了一個時，留下來的是那一個，所以結束後再等一下
            if gone.is_some_and(|t| t.elapsed() > Duration::from_secs(3)) {
                break;
            }
            if Instant::now() > end {
                let _ = c.kill();
                let _ = c.wait();
                return Err("新版一直沒有開好".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// 換回舊程式與更新前的資料。每一步重做都沒關係。
fn back(job: &Job) -> Result<()> {
    let (dir, old) = (job.path("dir"), job.home.join("old"));
    PROGRAM.iter().filter(|n| old.join(n).exists()).try_for_each(|n| copy_all(&old.join(n), &dir.join(n))).map_err(|e| format!("換回舊版失敗：{e}"))?;
    sys::set_version(job.s("shown"));
    let backup = job.path("backup");
    snapshot::restore(&job.path("data"), &backup, &backup.with_file_name(format!("{}-{}", job.to(), job.v["at"])))
}

fn finish(job: &Job, why: Option<&str>, tried: bool) -> Result<()> {
    if tried {
        let f = job.home.join("failed.json");
        let mut all: Vec<Value> = read(&f).as_array().cloned().unwrap_or_default();
        all.push(json!(job.to()));
        write(&f, &json!(all))?;
    }
    write(&job.home.join("result.json"), &json!({"from": job.s("from"), "to": job.to(), "ok": why.is_none(), "error": why, "back": tried}))?;
    fs::remove_file(job.home.join("job.json")).map_err(err)?;
    sys::at_login(None);
    clean(&job.home);
    prune(&job.path("backup"));
    Ok(())
}

/// 只留最近幾次更新的備份。資料夾名稱結尾是時間。
fn prune(latest: &Path) {
    let Some(dir) = latest.parent().filter(|d| d.ends_with("backups/update")) else { return };
    let at = |p: &Path| p.file_name().and_then(|n| n.to_str()?.rsplit('-').next()?.parse::<i64>().ok());
    let mut all: Vec<(i64, PathBuf)> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| Some((at(&e.path())?, e.path()))).collect();
    let mut times: Vec<i64> = all.iter().map(|x| x.0).collect();
    times.sort_unstable();
    times.dedup();
    let first = times.len().saturating_sub(KEEP);
    all.retain(|x| times[..first].contains(&x.0));
    for (_, p) in all {
        let _ = fs::remove_dir_all(p);
    }
}

fn open(job: &Job) -> Result<Child> {
    let args = job.v["args"].as_array().into_iter().flatten().filter_map(Value::as_str);
    Command::new(job.path("dir").join(job.s("exe"))).args(args).current_dir(job.path("dir"))
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(err)
}

fn wait(c: &mut Child, limit: Duration) -> Option<i32> {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if let Ok(Some(s)) = c.try_wait() {
            return Some(s.code().unwrap_or(-1));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = c.kill();
    let _ = c.wait();
    None
}

/// 來源不存在就略過。目的地正在執行也換得掉：先改名讓開，再放新的。
fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        fs::create_dir_all(to)?;
        return fs::read_dir(from)?.try_for_each(|e| { let e = e?; copy_all(&e.path(), &to.join(e.file_name())) });
    }
    if !from.exists() {
        return Ok(());
    }
    if let Some(p) = to.parent() {
        fs::create_dir_all(p)?;
    }
    let part = to.with_extension("part");
    fs::copy(from, &part)?;
    fs::File::options().write(true).open(&part)?.sync_all()?;
    if fs::rename(&part, to).is_err() {
        let aside = to.with_extension("replaced");
        let _ = fs::remove_file(&aside);
        fs::rename(to, &aside)?;
        fs::rename(&part, to)?;
        let _ = fs::remove_file(&aside);
    }
    Ok(())
}

/// 驗過的安裝檔在執行完之前都不讓別人改。
struct Held {
    data: Vec<u8>,
    _file: fs::File,
}

impl Held {
    fn open(p: &Path) -> Result<Self> {
        let mut o = fs::File::options();
        o.read(true);
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut o, 1); // FILE_SHARE_READ
        let mut f = o.open(p).map_err(|e| format!("找不到安裝檔：{e}"))?;
        let mut data = Vec::new();
        f.read_to_end(&mut data).map_err(err)?;
        Ok(Self { data, _file: f })
    }
}

/// 登錄檔：下次登入接著做，以及「應用程式」清單上的版本。
#[cfg(windows)]
mod sys {
    use std::path::Path;
    use windows_sys::Win32::System::Registry::*;

    const ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
    const APP: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Rondo";
    const ROOTS: [HKEY; 2] = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE];

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn get(root: HKEY, key: &str, name: &str) -> Option<String> {
        let (mut buf, mut size) = ([0u16; 128], 256u32);
        // SAFETY: 字串以 0 結尾，緩衝區與長度相符
        let r = unsafe { RegGetValueW(root, wide(key).as_ptr(), wide(name).as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size) };
        (r == 0).then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
    }

    fn set(root: HKEY, key: &str, name: &str, v: &str) {
        let v = wide(v);
        // SAFETY: 同上；長度包含結尾的 0
        unsafe { RegSetKeyValueW(root, wide(key).as_ptr(), wide(name).as_ptr(), REG_SZ, v.as_ptr().cast(), v.len() as u32 * 2) };
    }

    pub fn at_login(what: Option<(&Path, &Path)>) {
        match what {
            Some((exe, home)) => {
                let line = format!("\"{}\" --guard \"{}\"", exe.display(), home.display());
                // 系統只接受 260 個字以內
                if line.encode_utf16().count() < 260 {
                    set(HKEY_CURRENT_USER, ONCE, "RondoUpdate", &line);
                }
            }
            // SAFETY: 字串以 0 結尾
            None => drop(unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(ONCE).as_ptr(), wide("RondoUpdate").as_ptr()) }),
        }
    }

    pub fn version() -> String {
        ROOTS.iter().find_map(|r| get(*r, APP, "DisplayVersion")).unwrap_or_default()
    }

    pub fn set_version(v: &str) {
        for r in ROOTS {
            if !v.is_empty() && get(r, APP, "DisplayVersion").is_some() {
                set(r, APP, "DisplayVersion", v);
            }
        }
    }
}

#[cfg(not(windows))]
mod sys {
    use std::path::Path;

    pub fn at_login(_: Option<(&Path, &Path)>) {}

    pub fn version() -> String {
        String::new()
    }

    pub fn set_version(_: &str) {}
}
