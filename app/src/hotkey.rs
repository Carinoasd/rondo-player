//! Windows 的全域快速鍵：Rondo 不在前面時也有用。預設關閉。
use rondo_core::desk::{Key, HOTKEYS};
use std::sync::mpsc;
use std::thread::JoinHandle;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_DOWN, VK_LEFT, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_HOTKEY, WM_QUIT};

/// 登記中的快速鍵；放掉就取消。登記和收訊息必須在同一個執行緒。
pub struct Hotkeys {
    id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Hotkeys {
    /// 回傳登記不到的（多半是別的程式先用了）。
    pub fn new(press: impl Fn(Key) + Send + 'static) -> std::io::Result<(Self, Vec<String>)> {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("hotkeys".into()).spawn(move || {
            // SAFETY: msg 是有效的指標；快速鍵屬於這個執行緒，結束前由同一個執行緒取消
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                // 先建立訊息佇列，之後別的執行緒送來的才收得到
                PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                let mut taken = Vec::new();
                for (i, (name, key)) in HOTKEYS.iter().enumerate() {
                    let (vk, more) = match key {
                        Key::Next => (VK_RIGHT, MOD_NOREPEAT),
                        Key::Prev => (VK_LEFT, MOD_NOREPEAT),
                        Key::Volume(v) => (if *v > 0.0 { VK_UP } else { VK_DOWN }, 0),
                        _ => (VK_SPACE, MOD_NOREPEAT),
                    };
                    if RegisterHotKey(std::ptr::null_mut(), i as i32, MOD_CONTROL | MOD_ALT | more, u32::from(vk)) == 0 {
                        taken.push((*name).to_string());
                    }
                }
                let _ = tx.send((GetCurrentThreadId(), taken));
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_HOTKEY {
                        if let Some((_, key)) = HOTKEYS.get(msg.wParam) {
                            press(*key);
                        }
                    }
                }
                (0..HOTKEYS.len()).for_each(|i| {
                    UnregisterHotKey(std::ptr::null_mut(), i as i32);
                });
            }
        })?;
        let (id, taken) = rx.recv().map_err(std::io::Error::other)?;
        Ok((Self { id, thread: Some(thread) }, taken))
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        // SAFETY: 執行緒還沒結束（結束的唯一方式就是收到這個訊息）
        unsafe { PostThreadMessageW(self.id, WM_QUIT, 0, 0) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
