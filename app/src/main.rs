#![windows_subsystem = "windows"]
//! 視窗外殼：啟動本機伺服器，用自己的視窗顯示介面。
#[cfg(windows)]
mod hotkey;
#[cfg(windows)]
mod media;
#[cfg(target_os = "macos")]
mod mac;
mod updater;

use rondo_core::desk::Key;
use rondo_core::ext::net::{Https, Nowhere, Web};
use rondo_core::guard::{self, Start};
use rondo_core::player::find_mpv;
use rondo_core::server::{may_open, App, Config};
use rondo_core::trouble;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::NewWindowResponse;
use tauri::window::Color;
#[cfg(not(target_os = "macos"))]
use tauri::RunEvent;
use tauri::{AppHandle, Context, Manager, Url, WebviewUrl, WebviewWindowBuilder};

const PORT: u16 = 7474;
static HOME: OnceLock<Url> = OnceLock::new();
/// 剛更新完的第一次開啟：出錯時直接結束，讓旁邊的程式退回舊版，不等使用者按確定
static TRIAL: AtomicBool = AtomicBool::new(false);
/// 現在的伺服器；還原備份後會換一個。不能握著它，不然舊的關不掉。
static SERVER: Mutex<Weak<App>> = Mutex::new(Weak::new());

/// 伺服器已經存好結束了。
static DONE: AtomicBool = AtomicBool::new(false);

fn lock() -> std::sync::MutexGuard<'static, Weak<App>> {
    SERVER.lock().unwrap_or_else(|e| e.into_inner())
}

struct Args {
    data: PathBuf,
    port: Option<u16>,
    window: bool,
    keep: bool,
    null_audio: bool,
    offline: bool,
    /// 請執行中的 Rondo 存檔結束；安裝檔更新前會用
    quit: bool,
}

impl Args {
    fn read() -> Result<Self, String> {
        let var = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let mut a = Self { data: PathBuf::new(), port: None, window: true, keep: false, null_audio: false, offline: false, quit: false };
        let mut data = var("RONDO_DATA");
        let mut list = std::env::args_os().skip(1);
        while let Some(x) = list.next() {
            match x.to_str() {
                Some("--data") => data = Some(list.next().ok_or("--data 後面要有資料夾")?.into()),
                Some("--port") => a.port = Some(list.next().and_then(|p| p.to_str()?.parse().ok()).ok_or("--port 後面要有數字")?),
                Some("--no-window") => a.window = false,
                Some("--keep") => a.keep = true,
                Some("--null-audio") => a.null_audio = true,
                Some("--offline") => a.offline = true,
                Some("--quit") => a.quit = true,
                _ => return Err(format!("不認得的參數：{}", x.to_string_lossy())),
            }
        }
        a.data = match data {
            Some(d) => std::path::absolute(d).map_err(|e| e.to_string())?,
            #[cfg(target_os = "macos")]
            None => mac::data(&var("HOME").ok_or("找不到使用者的資料夾")?),
            #[cfg(not(target_os = "macos"))]
            None => var("LOCALAPPDATA").or_else(|| var("HOME")).ok_or("找不到使用者的資料夾")?.join("Rondo"),
        };
        Ok(a)
    }
}

fn main() {
    // Mac 第一版不自動更新：安裝那一段是 Windows 的安裝檔
    let setup = updater::setup().filter(|_| !cfg!(target_os = "macos"));
    if let [_, flag, home] = &std::env::args_os().collect::<Vec<_>>()[..] {
        if flag == "--guard" {
            return watch(Path::new(home), setup.as_ref());
        }
    }
    identify();
    #[cfg(target_os = "macos")]
    {
        mac::point_to_mpv(); // 還沒有別的執行緒，可以改環境變數
        mac::stay_quick();
    }
    let mut context: Context = tauri::generate_context!();
    let args = match Args::read() {
        Ok(a) => a,
        Err(e) => fatal(&e),
    };
    let version = context.package_info().version.clone();
    match if args.quit { Start::Normal } else { guard::on_start(&args.data, &version.to_string()) } {
        Start::Normal => {}
        Start::Trial => TRIAL.store(true, Ordering::SeqCst),
        Start::Leave => return,
    }
    let mut builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    {
        builder = mac::builder(builder).activate_ignoring_other_apps(args.window);
    }
    if let Some(s) = &setup {
        context.config_mut().plugins.0.insert("updater".into(), updater::config(s));
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    #[cfg(target_os = "macos")]
    let window = args.window;
    let app = builder
        // 已經在執行時，只把原本的視窗叫回來
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if args.iter().any(|a| a == "--quit") {
                match lock().upgrade() {
                    Some(s) => s.quit(),
                    None => app.exit(0), // 還在啟動
                }
            } else if !args.iter().any(|a| a == "--no-window") {
                show(app.clone());
            }
        }))
        .setup(move |app| {
            if args.quit {
                std::process::exit(0); // 沒有在執行，不用做什麼
            }
            let app = app.handle().clone();
            std::thread::spawn(move || {
                let window = args.window;
                let full = {
                    let app = app.clone();
                    move |on| if let Some(w) = app.get_webview_window("main") { let _ = w.set_fullscreen(on); }
                };
                let outer = app.clone();
                let setup = setup.filter(|_| !args.offline);
                // 還原備份後會用新的伺服器再來一次
                let attach = move |s: &Arc<App>| {
                    // Mac 登入時啟動的那一個會一直用下去，之後從選單列打開視窗時也要能選資料夾
                    if window || cfg!(target_os = "macos") {
                        let _ = s.full_screen.set(Box::new(full.clone()));
                        let _ = s.shell.set(Box::new(Desk(outer.clone())));
                    }
                    integrate(&outer, s);
                    #[cfg(target_os = "macos")]
                    mac::obey(s);
                    if TRIAL.load(Ordering::SeqCst) {
                        tokio::spawn(s.clone().prove(version.to_string(), window));
                    }
                    // 參數或位置不是一般文字時沒辦法原樣重開，就不提供更新
                    let list: Option<Vec<String>> = std::env::args_os().skip(1).map(|a| a.into_string().ok()).collect();
                    if let (Some(c), Some(list), Ok(exe)) = (setup.clone(), list, std::env::current_exe()) {
                        let online = updater::Online::new(outer.clone(), &c);
                        s.updates(c, version.clone(), Box::new(online), exe, list);
                    }
                };
                let data = args.data.clone();
                match serve(args, attach, || if window { show(app.clone()) }) {
                    Ok(()) => {
                        DONE.store(true, Ordering::SeqCst);
                        app.exit(0)
                    }
                    Err(e) => alert(&e, &trouble::start(&e, &data)),
                }
            });
            Ok(())
        })
        .build(context);
    match app {
        // 關掉視窗後繼續播；要不要結束由伺服器決定
        #[cfg(target_os = "macos")]
        Ok(app) => mac::run(app, window),
        #[cfg(not(target_os = "macos"))]
        Ok(app) => app.run(|_, event| if let RunEvent::ExitRequested { code: None, api, .. } = event { api.prevent_exit() }),
        Err(e) => trouble(&format!("無法啟動：{e}")),
    }
}

fn serve(args: Args, attach: impl Fn(&Arc<App>), ready: impl Fn()) -> Result<(), String> {
    std::fs::create_dir_all(&args.data).map_err(|e| trouble::folder(&args.data, &e))?;
    rondo_core::log_to(args.data.join("rondo.log"));
    let mpv = find_mpv().ok_or("找不到 mpv，請重新安裝，或設定環境變數 RONDO_MPV")?;
    let idle_exit = (!args.keep).then_some(Duration::from_secs(120));
    let web: Arc<dyn Web> = if args.offline { Arc::new(Nowhere) } else { Arc::new(Https::new()) };
    let config = Config { data: args.data, mpv, null_audio: args.null_audio, idle_exit, web, remote_port: rondo_core::remote::PORT };
    // 平常的連接埠被占用時換一個；使用者指定的就不換
    let ports = args.port.map_or(vec![PORT, 0], |p| vec![p]);
    rondo_core::server::serve(config, &ports, |app, port| {
        *lock() = Arc::downgrade(app);
        attach(app);
        // 還原備份後會再來一次，視窗還是原本那個
        if HOME.set(Url::parse(&format!("http://127.0.0.1:{port}/")).expect("固定的格式")).is_ok() {
            ready();
        }
    })
}

/// 在旁邊看著更新的那一個，沒有視窗。
fn watch(home: &Path, setup: Option<&rondo_core::update::Setup>) {
    if let Some(data) = home.parent() {
        rondo_core::log_to(data.join("rondo.log"));
    }
    if let Err(e) = guard::run(home, setup.map_or("", |s| &s.key), &guard::Limits::default()) {
        rondo_core::log(&format!("更新：{e}"));
    }
}

struct Desk(AppHandle);

impl rondo_core::shell::Shell for Desk {
    #[cfg(any(windows, target_os = "macos"))]
    fn pick_folder(&self) -> Option<PathBuf> {
        self.ask().pick_folder()
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn pick_backup(&self) -> Option<PathBuf> {
        let kind = lock().upgrade().map_or_else(|| "Rondo 備份".into(), |s| s.said("Rondo 備份"));
        self.ask().add_filter(kind, &[rondo_core::backup::EXT.trim_start_matches('.')]).pick_file()
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn save_as(&self, name: &str) -> Option<PathBuf> {
        self.ask().set_file_name(name).save_file()
    }

    #[cfg(windows)]
    fn reveal(&self, path: &Path) {
        // 檔案總管的 /select, 後面要直接接加引號的路徑，不能用一般的參數寫法；路徑裡不可能有引號
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
    }

    #[cfg(target_os = "macos")]
    fn reveal(&self, path: &Path) {
        let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(path).spawn().map(|mut c| c.wait());
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn pick_folder(&self) -> Option<PathBuf> {
        None
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn save_as(&self, _: &str) -> Option<PathBuf> {
        None
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    fn reveal(&self, _: &Path) {}
}

#[cfg(windows)]
impl Desk {
    fn ask(&self) -> rfd::FileDialog {
        let d = rfd::FileDialog::new();
        match self.0.get_webview_window("main") {
            Some(w) => d.set_parent(&w),
            None => d,
        }
    }
}

#[cfg(target_os = "macos")]
impl Desk {
    /// 選檔的視窗跟著 Rondo 走，先讓 Rondo 到最前面才看得到。
    fn ask(&self) -> rfd::FileDialog {
        let _ = self.0.get_webview_window("main").map(|w| w.set_focus());
        rfd::FileDialog::new()
    }
}

/// 和開始功能表捷徑用同一個代號，系統媒體控制才會顯示 Rondo 的名稱與圖示。
fn identify() {
    #[cfg(windows)]
    // SAFETY: 字串以 0 結尾，並且活到呼叫結束
    unsafe {
        let id: Vec<u16> = "rondo.player".encode_utf16().chain([0]).collect();
        windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(id.as_ptr());
    }
}

/// 接上系統匣與系統媒體控制。做不到時照常播放，只是少了那一項。還原備份後會對新的伺服器再做一次；
/// 圖示與媒體鍵活得比伺服器久，所以都不能握著它。
fn integrate(app: &AppHandle, core: &Arc<App>) {
    let rt = tokio::runtime::Handle::current();
    let press = {
        let core = Arc::downgrade(core);
        move |k: Key| {
            if let Some(core) = core.upgrade() {
                drop(rt.spawn(async move { core.press(k).await }));
            }
        }
    };
    drop(app.remove_tray_by_id("rondo"));
    let playing = Arc::new(AtomicBool::new(false));
    let items = match tray(app, press.clone()) {
        Ok(t) => {
            let app = app.clone();
            // 檔案總管還沒準備好時圖示放不上去，建立時也不會回報錯誤，所以每次都請系統改一次圖示，不在就會失敗。
            // 不用問位置的方式：圖示收在「^」裡時問不到
            let _ = core.tray.there.set(Box::new(move || app.tray_by_id("rondo").is_some_and(|t| !cfg!(windows) || t.set_tooltip(Some("Rondo")).is_ok())));
            t
        }
        Err(e) => {
            rondo_core::log(&format!("系統匣無法使用：{e}"));
            Vec::new()
        }
    };
    // 選單上的字：照選的語言，第一項看有沒有在播
    let label = {
        #[cfg(target_os = "macos")]
        let app = app.clone();
        let (core, playing) = (Arc::downgrade(core), playing.clone());
        Arc::new(move || {
            let Some(core) = core.upgrade() else { return };
            #[cfg(target_os = "macos")]
            mac::menu(&app, &core);
            for (item, text) in &items {
                let text = if *text == "播放" && playing.load(Ordering::SeqCst) { "暫停" } else { text };
                let _ = item.set_text(core.said(text));
            }
        })
    };
    // Mac 改選單要由主執行緒做。只交給它、不等它：正在結束時主執行緒停著，等下去就存不了檔
    #[cfg(target_os = "macos")]
    let label = {
        let app = app.clone();
        Arc::new(move || {
            let label = label.clone();
            let _ = app.run_on_main_thread(move || label());
        })
    };
    label();
    {
        let label = label.clone();
        let _ = core.tray.named.set(Box::new(move || label()));
    }
    {
        let app = app.clone();
        let _ = core.tray.mini.set(Box::new(move |on| if on { shrink(app.clone()) } else { grow(app.clone()) }));
    }
    #[cfg(windows)]
    {
        let (held, press) = (Mutex::new(None), press.clone());
        let _ = core.tray.hot.set(Box::new(move |on| {
            let mut held = held.lock().unwrap_or_else(|e| e.into_inner());
            *held = None; // 先取消舊的，才能重新登記
            if !on {
                return Vec::new();
            }
            match hotkey::Hotkeys::new(press.clone()) {
                Ok((h, taken)) => {
                    *held = Some(h);
                    taken
                }
                Err(e) => {
                    rondo_core::log(&format!("全域快速鍵無法使用：{e}"));
                    Vec::new()
                }
            }
        }));
        core.tray.apply_keys();
    }
    #[cfg(windows)]
    let mut media = media::Media::new(press).inspect_err(|e| rondo_core::log(&format!("系統媒體控制無法使用：{e}"))).ok();
    #[cfg(target_os = "macos")]
    let mut media = mac::Media::new(app, press);
    tokio::spawn(core.clone().follow_now(move |now| {
        if playing.swap(now.playing, Ordering::SeqCst) != now.playing {
            label();
        }
        #[cfg(windows)]
        if let Some(Err(e)) = media.as_mut().map(|m| m.show(now)) {
            rondo_core::log(&format!("系統媒體控制：{e}"));
        }
        #[cfg(target_os = "macos")]
        media.show(now);
    }));
}

/// 左鍵叫回視窗，右鍵是選單。回傳選單的每一項和它的字，播放狀態或語言改變時重寫。
fn tray(app: &AppHandle, press: impl Fn(Key) + Send + Sync + 'static) -> tauri::Result<Vec<(MenuItem<tauri::Wry>, &'static str)>> {
    let item = |id: &str, text: &'static str| MenuItem::with_id(app, id, text, true, None::<&str>).map(|i| (i, text));
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut items = vec![item("toggle", "播放")?, item("prev", "上一首")?, item("next", "下一首")?, item("quit", "離開")?];
    let menu = Menu::with_items(app, &[&items[0].0, &items[1].0, &items[2].0, &PredefinedMenuItem::separator(app)?, &items[3].0])?;
    // Mac 的選單列圖示按下去就是選單，所以打開視窗也放在裡面
    #[cfg(target_os = "macos")]
    {
        items.push(item("show", "打開 Rondo")?);
        menu.prepend_items(&[&items[4].0, &PredefinedMenuItem::separator(app)?])?;
    }
    let mut t = TrayIconBuilder::with_id("rondo").tooltip("Rondo").menu(&menu).show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(move |app, e| match e.id().as_ref() {
            "toggle" => press(Key::Toggle),
            "prev" => press(Key::Prev),
            "next" => press(Key::Next),
            "quit" => leave(app),
            #[cfg(target_os = "macos")]
            "show" => show(app.clone()),
            _ => {}
        })
        .on_tray_icon_event(|t, e| match e {
            TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } if !cfg!(target_os = "macos") => show(t.app_handle().clone()),
            _ => {}
        });
    #[cfg(target_os = "macos")]
    {
        t = t.icon_templated(tauri::include_image!("icons/mac/tray.png"));
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(i) = app.default_window_icon() {
        t = t.icon(i.clone());
    }
    t.build(app)?;
    Ok(items)
}

/// 存好資料再結束；萬一卡住，十秒後直接結束，不會留下關不掉的程式。
fn leave(app: &AppHandle) {
    match lock().upgrade() {
        Some(s) => s.quit(),
        None => app.exit(0),
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(10));
        rondo_core::log("結束太久，強制關閉");
        std::process::exit(0);
    });
}

/// 叫回視窗；已經關掉就重新開一個。
fn show(app: AppHandle) {
    // 在事件處理函式裡直接建立視窗會卡死，一律用另一個執行緒
    std::thread::spawn(move || {
        // 連按兩下系統匣會同時進來兩次，排隊才不會重複建立
        static ONE: Mutex<bool> = Mutex::new(false);
        let mut opened = ONE.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(target_os = "macos")]
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
        if let Some(w) = app.get_webview_window("main").or_else(|| app.get_webview_window("mini")) {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            return;
        }
        match open(&app) {
            Ok(()) => {
                *opened = true;
                // 從選單列打開時別的程式還在前面，要自己到最前面
                #[cfg(target_os = "macos")]
                let _ = app.get_webview_window("main").map(|w| w.set_focus());
            }
            // 之前開得起來，音樂可能正在播，不能為了視窗結束程式
            Err(e) if *opened => rondo_core::log(&format!("無法開啟視窗：{e}")),
            Err(e) => trouble(&format!("無法開啟視窗：{e}")),
        }
    });
}

/// 換成迷你播放器：小小一個，浮在其他視窗上面。
fn shrink(app: AppHandle) {
    std::thread::spawn(move || {
        if let Err(e) = open_mini(&app) {
            return rondo_core::log(&format!("無法開啟迷你播放器：{e}"));
        }
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.close();
        }
    });
}

fn open_mini(app: &AppHandle) -> tauri::Result<()> {
    if let Some(w) = app.get_webview_window("mini") {
        return w.set_focus();
    }
    let Some(home) = HOME.get() else { return Ok(()) };
    let mut url = home.clone();
    url.set_query(Some("mini"));
    let (w, h) = (400.0, 148.0);
    let [r, g, b0] = lock().upgrade().map_or([0x0d, 0x0e, 0x11], |s| s.backdrop());
    let mut b = WebviewWindowBuilder::new(app, "mini", WebviewUrl::External(url))
        .title("Rondo")
        .inner_size(w, h)
        .resizable(false)
        .maximizable(false)
        .always_on_top(true)
        .background_color(Color(r, g, b0, 0xff))
        .on_navigation(|url| url.origin() == HOME.get().expect("已設定").origin())
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_document_title_changed(|w, title| {
            let _ = w.set_title(&title);
        });
    if let Some(m) = app.primary_monitor()? {
        let (at, area) = (m.work_area().position.to_logical::<f64>(m.scale_factor()), m.work_area().size.to_logical::<f64>(m.scale_factor()));
        // 右下角，留一點邊和標題列的高度
        b = b.position(at.x + (area.width - w - 24.0).max(0.0), at.y + (area.height - h - 56.0).max(0.0));
    }
    b.build()?;
    Ok(())
}

/// 從迷你播放器換回平常的視窗。
fn grow(app: AppHandle) {
    std::thread::spawn(move || {
        if app.get_webview_window("main").is_none() {
            if let Err(e) = open(&app) {
                return rondo_core::log(&format!("無法開啟視窗：{e}"));
            }
        }
        if let Some(w) = app.get_webview_window("mini") {
            let _ = w.close();
        }
    });
}

fn open(app: &AppHandle) -> tauri::Result<()> {
    let Some(home) = HOME.get() else { return Ok(()) }; // 還在啟動，等一下就會自己開
    let (mut w, mut h) = (1440.0, 900.0);
    if let Some(m) = app.primary_monitor()? {
        let area = m.work_area().size.to_logical::<f64>(m.scale_factor());
        (w, h) = (area.width.min(w), (area.height - 40.0).min(h));
    }
    let [r, g, b] = lock().upgrade().map_or([0x0d, 0x0e, 0x11], |s| s.backdrop());
    let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(home.clone()));
    #[cfg(target_os = "macos")]
    let win = win.on_download(|_, e| mac::downloaded(e));
    win
        .title("Rondo")
        .inner_size(w, h)
        .center()
        .background_color(Color(r, g, b, 0xff)) // 與選的外觀同色，載入時不會閃另一種顏色
        .on_navigation(|url| url.origin() == HOME.get().expect("已設定").origin())
        // 介面裡的外部連結（資料來源與授權條款）交給平常的瀏覽器，其他一律不開
        .on_new_window(|url, _| {
            if may_open(url.as_str()) {
                browse(url.as_str());
            }
            NewWindowResponse::Deny
        })
        .on_document_title_changed(|w, title| {
            let _ = w.set_title(&title);
        })
        .build()?;
    Ok(())
}

fn browse(url: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        // SAFETY: 兩個字串都以 0 結尾，並且活到呼叫結束；網址已確認是清單內網域的 https
        unsafe { ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), wide(url).as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("/usr/bin/open").arg(url).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

fn fatal(msg: &str) -> ! {
    alert(msg, msg)
}

fn trouble(e: &str) -> ! {
    alert(e, &trouble::start(e, &rondo_core::log_folder().unwrap_or_default()))
}

/// `log` 寫進紀錄，`msg` 給使用者看，換成上次選的語言。
fn alert(log: &str, msg: &str) -> ! {
    rondo_core::log(log);
    #[cfg(windows)]
    if !TRIAL.load(Ordering::SeqCst) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
        let msg = rondo_core::lang::said(&rondo_core::log_folder().map_or_else(String::new, |d| rondo_core::lang::read(&d)), msg);
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        // SAFETY: 兩個字串都以 0 結尾，並且活到呼叫結束
        unsafe { MessageBoxW(std::ptr::null_mut(), wide(&msg).as_ptr(), wide("Rondo").as_ptr(), MB_ICONERROR) };
    }
    #[cfg(target_os = "macos")]
    if !TRIAL.load(Ordering::SeqCst) {
        mac::say(&rondo_core::lang::said(&rondo_core::log_folder().map_or_else(String::new, |d| rondo_core::lang::read(&d)), msg));
    }
    std::process::exit(1)
}
