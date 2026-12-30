//! 防止電腦睡眠、開機自動啟動。兩者平常都關著。
use crate::db::lock;
use crate::server::{self as srv, Ctx, Reply};
use axum::body::Bytes;
use axum::extract::State;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};

type Startup = Box<dyn Fn(Option<bool>) -> Result<bool, String> + Send + Sync>;

pub struct Power {
    awake: Mutex<Option<Awake>>,
    /// 正在播到網路播放機：聲音不從這台電腦出來，系統會以為沒人在用。和使用者的設定分開，設定頁看不到
    far: Mutex<Option<Awake>>,
    /// 登入後自動在背景啟動，只有安裝好的程式才有：給了值就改，都回傳現在的設定
    pub startup: OnceLock<Startup>,
}

impl Power {
    pub fn new(awake: bool) -> Self {
        let startup = OnceLock::new();
        #[cfg(windows)]
        if let Some(run) = run_key::Run::of_this_program() {
            run.refresh();
            let _ = startup.set(Box::new(move |to| run.set(to)) as Startup);
        }
        #[cfg(target_os = "macos")]
        if let Some(run) = agent::Agent::of_this_program() {
            run.refresh();
            let _ = startup.set(Box::new(move |to| run.set(to)) as Startup);
        }
        Self { awake: Mutex::new(awake.then(Awake::hold).flatten()), far: Mutex::new(None), startup }
    }

    /// 播到網路播放機時撐著不睡，停下來就放開；可以一直叫。撐不住（系統不答應）時是假。
    pub fn far(&self, on: bool) -> bool {
        let mut far = lock(&self.far);
        if on != far.is_some() {
            *far = if on { Awake::hold() } else { None };
        }
        on == far.is_some()
    }

    fn json(&self) -> Result<Value, String> {
        let startup = self.startup.get().map(|f| f(None)).transpose()?;
        Ok(json!({"awake": lock(&self.awake).is_some(), "startup": startup}))
    }
}

/// 螢幕照樣會關，只是電腦不會自己睡著；放掉就恢復。
struct Awake {
    #[cfg(windows)]
    request: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(target_os = "macos")]
    child: std::process::Child,
}

#[cfg(windows)]
// SAFETY: 這是核心物件的代號，可以在任何執行緒使用與關閉
unsafe impl Send for Awake {}

impl Awake {
    #[cfg(windows)]
    fn hold() -> Option<Self> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Power::{PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest};
        use windows_sys::Win32::System::Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0};
        let mut why: Vec<u16> = "Rondo\0".encode_utf16().collect();
        let context = REASON_CONTEXT { Version: 0, Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING, Reason: REASON_CONTEXT_0 { SimpleReasonString: why.as_mut_ptr() } };
        // SAFETY: 參數都活到呼叫結束，字串以 0 結尾
        unsafe {
            let request = PowerCreateRequest(&context);
            if request.is_null() || request == INVALID_HANDLE_VALUE {
                return None;
            }
            if PowerSetRequest(request, PowerRequestSystemRequired) == 0 {
                CloseHandle(request);
                return None;
            }
            Some(Self { request })
        }
    }

    /// 系統附的 `caffeinate`；`-w` 讓它在 Rondo 結束時（當掉也算）自己放開。
    #[cfg(target_os = "macos")]
    fn hold() -> Option<Self> {
        use std::process::{Command, Stdio};
        Command::new("/usr/bin/caffeinate").args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok().map(|child| Self { child })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn hold() -> Option<Self> {
        Some(Self {})
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: 代號由 PowerCreateRequest 取得，只關閉一次；關閉後要求就取消了
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.request) };
    }
}

/// 正在用電池。Windows 與 Mac 問得到。
#[cfg(windows)]
pub fn on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: 全部是數字，0 是合法的值；只寫進這個變數
    unsafe {
        let mut s: SYSTEM_POWER_STATUS = std::mem::zeroed();
        GetSystemPowerStatus(&mut s) != 0 && s.ACLineStatus == 0
    }
}

/// 背景分析每一段都會問，所以一分鐘內用同一個答案。
#[cfg(target_os = "macos")]
pub fn on_battery() -> bool {
    use std::time::{Duration, Instant};
    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut last = lock(&LAST);
    if let Some((_, on)) = last.filter(|l| l.0.elapsed() < Duration::from_secs(60)) {
        return on;
    }
    let on = std::process::Command::new("/usr/bin/pmset").args(["-g", "batt"]).output().is_ok_and(|o| battery(&String::from_utf8_lossy(&o.stdout)));
    *last = Some((Instant::now(), on));
    on
}

/// `pmset -g batt` 的第一行寫著現在用的是哪一種電。
#[cfg(any(target_os = "macos", test))]
fn battery(said: &str) -> bool {
    said.lines().next().is_some_and(|l| l.contains("'Battery Power'"))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn on_battery() -> bool {
    false
}

/// Mac 登入時啟動：放在使用者自己的 `~/Library/LaunchAgents`，不需要管理員權限，系統設定的「登入項目」看得到也關得掉。
#[cfg(any(target_os = "macos", all(unix, test)))]
mod agent {
    use std::path::{Path, PathBuf};

    const NAME: &str = "rondo.player";

    pub struct Agent {
        file: PathBuf,
        exe: String,
    }

    impl Agent {
        /// 測試與命令列工具不能登記自己；要是裝好的 `Rondo.app`。
        #[cfg(target_os = "macos")]
        pub fn of_this_program() -> Option<Self> {
            let exe = std::env::current_exe().ok()?;
            let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
            bundled(&exe).then(|| Self::new(&PathBuf::from(home).join("Library/LaunchAgents"), &exe)).flatten()
        }

        pub fn new(dir: &Path, exe: &Path) -> Option<Self> {
            Some(Self { file: dir.join(format!("{NAME}.plist")), exe: exe.to_str()?.into() })
        }

        /// 沒有視窗也不能因為閒置就自己結束，手機才連得到。
        fn text(&self) -> String {
            let exe = self.exe.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            format!(r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{NAME}</string>
	<key>AssociatedBundleIdentifiers</key>
	<string>{NAME}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{exe}</string>
		<string>--no-window</string>
		<string>--keep</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#)
        }

        /// 程式搬到別的資料夾後，把登記的位置改成新的。
        pub fn refresh(&self) {
            if !moved_aside(&self.exe) && std::fs::read_to_string(&self.file).is_ok_and(|t| t != self.text()) {
                let _ = self.set(Some(true));
            }
        }

        pub fn set(&self, to: Option<bool>) -> Result<bool, String> {
            let no = |e: std::io::Error| format!("無法更改開機啟動：{e}");
            match to {
                None => {}
                Some(true) if moved_aside(&self.exe) => return Err("請先把 Rondo 拖到「應用程式」資料夾，再從那裡打開".into()),
                Some(true) => {
                    std::fs::create_dir_all(self.file.parent().unwrap_or(Path::new("/"))).map_err(no)?;
                    let part = self.file.with_extension("new");
                    std::fs::write(&part, self.text()).and_then(|()| std::fs::rename(&part, &self.file)).map_err(no)?;
                }
                Some(false) => match std::fs::remove_file(&self.file) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(no(e)),
                    _ => {}
                },
            }
            Ok(self.file.is_file())
        }
    }

    fn bundled(exe: &Path) -> bool {
        exe.ancestors().nth(3).and_then(Path::extension).is_some_and(|x| x.eq_ignore_ascii_case("app"))
    }

    /// 還在下載來的磁碟映像檔裡，或系統為了安全把它放在每次都不同的唯讀位置。登記了也會失效。
    fn moved_aside(exe: &str) -> bool {
        let disk = exe.strip_prefix("/Volumes/").and_then(|p| p.split('/').next()).and_then(|d| d.strip_prefix("Rondo"));
        exe.contains("/AppTranslocation/") || disk.is_some_and(|n| n.trim().bytes().all(|b| b.is_ascii_digit()))
    }

    #[test]
    fn turns_on_and_off() {
        let tmp = tempfile::tempdir().unwrap();
        let (dir, exe) = (tmp.path().join("Library/LaunchAgents"), "/Applications/甲 & 乙/Rondo.app/Contents/MacOS/rondo");
        let run = Agent::new(&dir, Path::new(exe)).unwrap();
        run.refresh();
        assert_eq!(run.set(None), Ok(false), "沒打開時不會自己登記");
        assert_eq!(run.set(Some(true)), Ok(true));
        let text = std::fs::read_to_string(&run.file).unwrap();
        assert!(text.contains("<string>/Applications/甲 &amp; 乙/Rondo.app/Contents/MacOS/rondo</string>\n\t\t<string>--no-window</string>"), "{text}");
        let new = Agent::new(&dir, Path::new("/Users/x/Rondo.app/Contents/MacOS/rondo")).unwrap();
        new.refresh();
        assert_eq!(std::fs::read_to_string(&run.file).unwrap(), new.text());
        for aside in ["/private/var/folders/a/T/AppTranslocation/B/d/Rondo.app/Contents/MacOS/rondo", "/Volumes/Rondo/Rondo.app/Contents/MacOS/rondo"] {
            let run = Agent::new(&dir, Path::new(aside)).unwrap();
            run.refresh();
            assert!(run.set(Some(true)).is_err());
            assert_eq!(std::fs::read_to_string(&run.file).unwrap(), new.text(), "不能蓋掉原本的");
        }
        assert_eq!((run.set(Some(false)), run.set(Some(false))), (Ok(false), Ok(false)));
        assert!(!moved_aside("/Volumes/Rondo 音樂/Rondo.app") && moved_aside("/Volumes/Rondo 1/Rondo.app"));
        assert!(bundled(Path::new(exe)) && !bundled(Path::new("/usr/local/bin/rondo")) && !bundled(Path::new("/rondo")));
    }
}

/// 目前使用者的登入啟動項目，不需要管理員權限。
#[cfg(windows)]
mod run_key {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ};

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    pub struct Run {
        name: &'static str,
        command: String,
    }

    impl Run {
        /// 測試與命令列工具不能登記自己。
        pub fn of_this_program() -> Option<Self> {
            let exe = std::env::current_exe().ok()?;
            if exe.file_stem()?.eq_ignore_ascii_case("rondo") { Self::new("Rondo", exe.to_str().map(str::to_string)) } else { None }
        }

        fn new(name: &'static str, exe: Option<String>) -> Option<Self> {
            // 沒有視窗也不能因為閒置就自己結束，手機才連得到
            Some(Self { name, command: format!("\"{}\" --no-window --keep", exe?) })
        }

        fn now(&self) -> Option<String> {
            let (mut buf, mut len) = ([0u16; 2048], 4096u32);
            // SAFETY: 名稱都以 0 結尾，緩衝區的大小照實給
            let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, wide(KEY).as_ptr(), wide(self.name).as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len) };
            (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
        }

        /// 程式搬到別的資料夾後，把登記的位置改成新的。
        pub fn refresh(&self) {
            if self.now().is_some_and(|x| x != self.command) {
                let _ = self.set(Some(true));
            }
        }

        pub fn set(&self, to: Option<bool>) -> Result<bool, String> {
            let (key, name, text) = (wide(KEY), wide(self.name), wide(&self.command));
            // SAFETY: 名稱與內容都以 0 結尾，並且活到呼叫結束
            let r = match to {
                None => ERROR_SUCCESS,
                Some(true) => unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, text.as_ptr().cast(), text.len() as u32 * 2) },
                Some(false) => unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) },
            };
            if r != ERROR_SUCCESS && !(to == Some(false) && r == ERROR_FILE_NOT_FOUND) {
                return Err(format!("無法更改開機啟動：{r}"));
            }
            Ok(self.now().is_some())
        }
    }

    #[test]
    fn turns_on_and_off() {
        let run = Run::new("Rondo-test", Some(r"C:\資料 夾\rondo.exe".into())).unwrap();
        assert_eq!(run.set(Some(false)), Ok(false));
        run.refresh();
        assert_eq!(run.now(), None, "沒打開時不會自己登記");
        assert_eq!(run.set(Some(true)), Ok(true));
        assert_eq!(run.now().as_deref(), Some(r#""C:\資料 夾\rondo.exe" --no-window --keep"#));
        let moved = Run::new("Rondo-test", Some(r"D:\rondo.exe".into())).unwrap();
        moved.refresh();
        assert_eq!(run.now(), Some(moved.command.clone()));
        assert_eq!((run.set(Some(false)), run.set(Some(false)), run.now()), (Ok(false), Ok(false), None));
        assert!(Run::of_this_program().is_none());
    }
}

pub async fn view(State(app): State<Ctx>) -> Reply {
    srv::ok(app.power.json().map_err(srv::internal)?)
}

pub async fn change(State(app): State<Ctx>, body: Bytes) -> Reply {
    let b: Value = serde_json::from_slice(&body).map_err(srv::bad)?;
    if let Some(on) = b["awake"].as_bool() {
        let held = if on { Some(Awake::hold().ok_or_else(|| srv::internal("無法防止電腦睡眠".into()))?) } else { None };
        *lock(&app.power.awake) = held;
        app.db.write(move |db| crate::library::kv_set(db, "ph_awake", &json!(on))).await.map_err(srv::internal)?;
    }
    if let Some(on) = b["startup"].as_bool() {
        app.power.startup.get().ok_or_else(srv::not_found)?(Some(on)).map_err(srv::internal)?;
    }
    view(State(app)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_is_read_from_the_first_line() {
        assert!(battery("Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t80%; discharging"));
        assert!(!battery("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t80%; 'Battery Power'"));
        assert!(!battery(""));
    }

    #[test]
    fn playing_far_away_is_not_the_setting() {
        let p = Power { awake: Mutex::new(None), far: Mutex::new(None), startup: OnceLock::new() };
        assert!(p.far(true) && p.far(true));
        assert_eq!(p.json().unwrap()["awake"], false, "不是使用者開的");
        assert!(p.far(false) && p.far(false) && lock(&p.far).is_none());
    }
}
