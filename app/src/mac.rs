//! 只有 Mac 才有的部分：資料放哪裡、找 mpv、上方的選單、媒體鍵與「正在播放」、結束前先存檔。
use crate::{leave, lock, show, DONE};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::AnyThread;
use objc2_app_kit::NSImage;
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSActivityOptions, NSData, NSMutableDictionary, NSNumber, NSProcessInfo, NSString};
use objc2_media_player::*;
use rondo_core::desk::{Key, Now};
use rondo_core::server::App;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr::NonNull;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem as Usual, Submenu};
use tauri::webview::DownloadEvent;
use tauri::{AppHandle, Builder, RunEvent, Url, Wry};
use tokio::signal::unix::{signal, SignalKind};

/// 和其他 Mac 程式一樣放在「資源庫」裡。時光機會備份這裡，移除程式時也不會被丟掉。
pub fn data(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Rondo")
}

/// 從 Finder 打開的程式拿不到終端機的 PATH，所以自己看常見的地方。先用附在 `Rondo.app` 裡的。
pub fn point_to_mpv() {
    if std::env::var_os("RONDO_MPV").is_some_and(|v| !v.is_empty()) {
        return;
    }
    let own = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("mpv/mpv")));
    let rest = ["/opt/homebrew/bin/mpv", "/usr/local/bin/mpv", "/Applications/mpv.app/Contents/MacOS/mpv"].map(PathBuf::from);
    if let Some(p) = own.into_iter().chain(rest).find(|p| p.is_file()) {
        std::env::set_var("RONDO_MPV", p);
    }
}

/// 從 Finder 打開的程式同時只能開 256 個檔案與連線，手機多連幾條就會用完；視窗關掉、只剩音樂時，系統也會把 Rondo 放慢，
/// 手機連線與睡眠定時會跟著慢。兩件都要說一聲；電腦照樣會自己睡著，不讓它睡的是另一個設定。
pub fn stay_quick() {
    // SAFETY: 只讀寫自己的上限，結構由系統填好
    unsafe {
        let mut l: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) == 0 && l.rlim_cur < 8192 {
            l.rlim_cur = l.rlim_max.min(8192);
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
    }
    let why = NSString::from_str("Playing music and serving phones");
    let hold = NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiatedAllowingIdleSystemSleep, &why);
    std::mem::forget(hold); // 到程式結束為止
}

/// 匯出的清單存到「下載項目」，存好就指給使用者看。沒有這一段，系統會直接不理。
pub fn downloaded(e: DownloadEvent) -> bool {
    // Mac 存好時不會說存在哪裡，要自己記著開始時的位置
    static GOING: Mutex<Vec<(Url, PathBuf)>> = Mutex::new(Vec::new());
    let mut going = GOING.lock().unwrap_or_else(|e| e.into_inner());
    match e {
        DownloadEvent::Requested { url, destination } => going.push((url, destination.clone())),
        DownloadEvent::Finished { url, success, .. } => {
            if let Some((_, to)) = going.iter().position(|g| g.0 == url).map(|i| going.remove(i)).filter(|_| success) {
                let _ = Command::new("/usr/bin/open").arg("-R").arg(to).spawn();
            }
        }
        _ => {}
    }
    true
}

/// 開不起來時說明原因。這時不一定有事件迴圈，所以請系統的 `osascript` 來顯示；內容當成參數給，不會被當成程式。
pub fn say(msg: &str) {
    let _ = Command::new("/usr/bin/osascript").args(["-e", "on run a", "-e", "display alert \"Rondo\" message (item 1 of a) as critical", "-e", "end run", "--"]).arg(msg)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

/// 從 Dock 結束、登出、關機時，系統不會等我們：這裡擋住最後一步，讓伺服器先存好。
/// 平常不到一秒；背景工作正忙時伺服器自己要等五秒才開始存，所以最多等十二秒。
pub fn last_call() {
    let Some(core) = lock().upgrade().filter(|_| !DONE.load(Ordering::SeqCst)) else { return };
    core.quit();
    drop(core);
    let end = Instant::now() + Duration::from_secs(12);
    while !DONE.load(Ordering::SeqCst) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 主程式的事件迴圈。登入時在背景啟動的（沒有視窗），Dock 上不要有圖示，也不要搶到最前面；打開視窗才有。
pub fn run(mut app: tauri::App, window: bool) {
    if !window {
        app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    }
    app.run(|app, event| match event {
        // 關掉視窗後繼續播；要不要結束由伺服器決定
        RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        RunEvent::Reopen { .. } => show(app.clone()),
        RunEvent::Exit => last_call(),
        _ => {}
    })
}

/// 登入時啟動的歸系統的 launchd 管，登出或在「登入項目」關掉時，它只送一個訊號來。收到就存檔結束。
pub fn obey(core: &Arc<App>) {
    let core = Arc::downgrade(core);
    let Ok(mut term) = signal(SignalKind::terminate()) else { return };
    tokio::spawn(async move {
        if term.recv().await.is_some() {
            if let Some(core) = core.upgrade() {
                core.quit();
            }
        }
    });
}

// ---------- 上方的選單 ----------

/// 不用 Tauri 預設的選單：它的「結束」會直接結束，來不及存檔。
pub fn builder(b: Builder<Wry>) -> Builder<Wry> {
    b.enable_macos_default_menu(false).on_menu_event(|app, e| match e.id().as_ref() {
        "mac-quit" => leave(app),
        "mac-show" => show(app.clone()),
        _ => {}
    })
}

/// 照現在的語言重做一次。沒有「編輯」的話，⌘C、⌘V 在輸入框裡沒有作用。
pub fn menu(app: &AppHandle, core: &App) {
    // 上次用的語言，沒有變就不重做
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = core.said("結束 Rondo");
    if last.as_ref() == Some(&now) {
        return;
    }
    if let Err(e) = make(app, core).and_then(|m| app.set_menu(m)) {
        rondo_core::log(&format!("選單無法使用：{e}"));
    }
    *last = Some(now);
}

fn make(app: &AppHandle, core: &App) -> tauri::Result<Menu<Wry>> {
    let t = |s: &str| core.said(s);
    let line = || Usual::separator(app);
    let own = Submenu::with_items(app, "Rondo", true, &[
        &Usual::hide(app, Some(&t("隱藏 Rondo")))?, &Usual::hide_others(app, Some(&t("隱藏其他")))?, &Usual::show_all(app, Some(&t("全部顯示")))?,
        &line()?, &MenuItem::with_id(app, "mac-quit", t("結束 Rondo"), true, Some("CmdOrCtrl+Q"))?,
    ])?;
    let edit = Submenu::with_items(app, t("編輯"), true, &[
        &Usual::undo(app, Some(&t("還原")))?, &Usual::redo(app, Some(&t("重做")))?, &line()?,
        &Usual::cut(app, Some(&t("剪下")))?, &Usual::copy(app, Some(&t("拷貝")))?, &Usual::paste(app, Some(&t("貼上")))?, &Usual::select_all(app, Some(&t("全選")))?,
    ])?;
    let window = Submenu::with_items(app, t("視窗"), true, &[
        &Usual::minimize(app, Some(&t("縮到最小")))?, &Usual::fullscreen(app, Some(&t("全螢幕")))?, &Usual::close_window(app, Some(&t("關閉視窗")))?, &line()?,
        &MenuItem::with_id(app, "mac-show", t("打開 Rondo"), true, Some("CmdOrCtrl+0"))?,
    ])?;
    Menu::with_items(app, &[&own, &edit, &window])
}

// ---------- 媒體鍵與「正在播放」 ----------

/// 鍵盤的媒體鍵、耳機上的按鈕、控制中心與鎖定畫面。全部在主執行緒上做。
pub struct Media {
    app: AppHandle,
    shown: Now,
}

impl Media {
    pub fn new(app: &AppHandle, press: impl Fn(Key) + Send + Sync + Clone + 'static) -> Self {
        let _ = app.run_on_main_thread(move || listen(press));
        Self { app: app.clone(), shown: Now::default() }
    }

    pub fn show(&mut self, now: &Now) {
        // 封面只在換了的時候讀；沒換時沿用上次給系統的
        let cover = (now.cover != self.shown.cover || now.id != self.shown.id).then(|| now.cover.as_deref().and_then(|f| std::fs::read(f).ok()));
        self.shown = now.clone();
        let now = now.clone();
        let _ = self.app.run_on_main_thread(move || tell(&now, cover));
    }
}

type Pressed = dyn Fn(NonNull<MPRemoteCommandEvent>) -> MPRemoteCommandHandlerStatus;

/// 還原備份後會再來一次，所以先拿掉舊的。
fn listen(press: impl Fn(Key) + Send + Sync + Clone + 'static) {
    // SAFETY: 在主執行緒上呼叫；系統會自己留著交給它的區塊
    unsafe {
        let c = MPRemoteCommandCenter::sharedCommandCenter();
        let keys = [(c.playCommand(), Key::Play), (c.pauseCommand(), Key::Pause), (c.stopCommand(), Key::Pause), (c.togglePlayPauseCommand(), Key::Toggle), (c.nextTrackCommand(), Key::Next), (c.previousTrackCommand(), Key::Prev)];
        for (command, key) in keys {
            let press = press.clone();
            let go: RcBlock<Pressed> = RcBlock::new(move |_| {
                press(key);
                MPRemoteCommandHandlerStatus::Success
            });
            command.removeTarget(None);
            command.addTargetWithHandler(&go);
            command.setEnabled(true);
        }
        let seek = c.changePlaybackPositionCommand();
        let go: RcBlock<Pressed> = RcBlock::new(move |e: NonNull<MPRemoteCommandEvent>| {
            // 這個命令給的一定是這一種
            match e.as_ref().downcast_ref::<MPChangePlaybackPositionCommandEvent>() {
                Some(e) => {
                    press(Key::Seek(e.positionTime()));
                    MPRemoteCommandHandlerStatus::Success
                }
                None => MPRemoteCommandHandlerStatus::CommandFailed,
            }
        });
        seek.removeTarget(None);
        seek.addTargetWithHandler(&go);
        seek.setEnabled(true);
    }
}

/// `cover`：換了封面時是新的內容，沒有封面時裡面是空的。
fn tell(now: &Now, cover: Option<Option<Vec<u8>>>) {
    // SAFETY: 在主執行緒上呼叫，每一項都是系統規定的型別
    unsafe {
        let center = MPNowPlayingInfoCenter::defaultCenter();
        if now.id.is_none() {
            center.setNowPlayingInfo(None);
            return center.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
        }
        let info = NSMutableDictionary::<NSString, AnyObject>::new();
        for (key, text) in [(MPMediaItemPropertyTitle, &now.title), (MPMediaItemPropertyArtist, &now.artist), (MPMediaItemPropertyAlbumTitle, &now.album)] {
            info.insert(key, &**NSString::from_str(text));
        }
        // 速度給 0，暫停時系統才不會自己往前數
        for (key, n) in [(MPMediaItemPropertyPlaybackDuration, now.dur), (MPNowPlayingInfoPropertyElapsedPlaybackTime, now.pos.min(now.dur)), (MPNowPlayingInfoPropertyPlaybackRate, f64::from(u8::from(now.playing)))] {
            info.insert(key, &**NSNumber::new_f64(n));
        }
        let art: Option<Retained<AnyObject>> = match cover {
            Some(new) => new.and_then(|b| picture(&b)).map(|a| a.into_super().into()),
            None => center.nowPlayingInfo().and_then(|old| old.objectForKey(MPMediaItemPropertyArtwork)),
        };
        if let Some(a) = art {
            info.insert(MPMediaItemPropertyArtwork, &*a);
        }
        center.setNowPlayingInfo(Some(&info));
        center.setPlaybackState(if now.playing { MPNowPlayingPlaybackState::Playing } else { MPNowPlayingPlaybackState::Paused });
    }
}

/// 封面壞了也要顯示曲名，所以讀不出來就不給。
fn picture(data: &[u8]) -> Option<Retained<MPMediaItemArtwork>> {
    let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(data))?;
    let size = image.size();
    // SAFETY: 區塊握著圖片，回傳的指標在區塊活著時都有效
    unsafe {
        let give = RcBlock::new(move |_: CGSize| NonNull::from(&*image));
        Some(MPMediaItemArtwork::initWithBoundsSize_requestHandler(MPMediaItemArtwork::alloc(), size, &give))
    }
}
