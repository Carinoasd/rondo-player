//! 打開網頁，跑一次檢查。視窗關掉、Ctrl+C、網頁關掉都會先還原再結束。

use check::look;
use check::page::Ui;
use check::run::{self, Config};
use std::io::Write;

/// 視窗關掉後就沒有地方寫了，`println!` 會整個停掉，還原就做不完
macro_rules! say {
    ($($a:tt)*) => {{ let _ = writeln!(std::io::stdout(), $($a)*); }};
}

fn main() {
    let mut open = true;
    let mut port = 0;
    let mut cfg = Config::default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--no-open" => open = false,
            "--port" => port = args.next().and_then(|p| p.parse().ok()).unwrap_or_else(|| quit("--port 後面要是數字")),
            // 給測試：從哪張網卡找、直接指定音樂伺服器的描述檔
            "--from" => cfg.search.from.push(args.next().and_then(|p| p.parse().ok()).unwrap_or_else(|| quit("--from 後面要是位址"))),
            "--server" => cfg.servers.push(args.next().and_then(|u| lumin::http::Url::parse(&u)).unwrap_or_else(|| quit("--server 後面要是網址"))),
            _ => quit("rondo-check [--no-open] [--port 埠]"),
        }
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap_or_else(|e| quit(&format!("開不起來：{e}")));
    rt.block_on(async {
        let ui = Ui::new(run::steps());
        let url = ui.open(port).await.unwrap_or_else(|e| quit(&format!("開不起來：{e}")));
        say!("Rondo 小檢查 / Rondo check\n");
        say!("網頁沒有自己打開的話，把這個網址貼到瀏覽器：\nIf the page did not open, paste this into your browser:\n\n  {url}\n");
        say!("做完之前請不要關掉這個視窗。\nPlease keep this window open until you are done.");
        if open {
            look::browse(&url);
            look::awake();
        }
        let mut signals = Signals::new();
        let work = run::run(ui.clone(), cfg);
        tokio::pin!(work);
        let mut asked = false;
        loop {
            tokio::select! {
                () = &mut work => break,
                // 第二次就不等了
                () = signals.any() => {
                    if asked {
                        std::process::exit(1);
                    }
                    asked = true;
                    say!("\n正在還原，請等一下……\nRestoring, please wait…");
                    ui.stop();
                }
                () = ui.watch(), if !asked => {
                    asked = true;
                    say!("\n網頁關掉了，正在還原……\nThe page was closed. Restoring…");
                    ui.stop();
                }
            }
        }
        // 報告出來了：等他看完按結束或關掉網頁
        if !asked {
            tokio::select! {
                () = ui.closed() => {}
                () = signals.any() => {}
                () = ui.watch() => {}
            }
        }
        say!("\n結束了，可以關掉這個視窗。\nDone. You can close this window.");
    });
    // 網頁的複製檔在 Ui 放手時刪掉；網頁那邊的工作還握著，所以先收掉 runtime
    drop(rt);
}

fn quit(why: &str) -> ! {
    eprintln!("{why}");
    std::process::exit(2)
}

/// 終端機關掉（HUP）、Ctrl+C、關機（TERM）
#[cfg(unix)]
struct Signals([Option<tokio::signal::unix::Signal>; 3]);

#[cfg(unix)]
impl Signals {
    fn new() -> Signals {
        use tokio::signal::unix::{signal, SignalKind};
        Signals([SignalKind::hangup(), SignalKind::interrupt(), SignalKind::terminate()].map(|k| signal(k).ok()))
    }

    async fn any(&mut self) {
        async fn one(s: &mut Option<tokio::signal::unix::Signal>) {
            match s {
                Some(s) => drop(s.recv().await),
                None => std::future::pending().await,
            }
        }
        let [a, b, c] = &mut self.0;
        tokio::select! { () = one(a) => {}, () = one(b) => {}, () = one(c) => {} }
    }
}

#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    fn new() -> Signals {
        Signals
    }

    async fn any(&mut self) {
        let _ = tokio::signal::ctrl_c().await;
    }
}
