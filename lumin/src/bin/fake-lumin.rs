//! 在這台電腦開一台模擬的 LUMIN，可以拿 Rondo 或別的 OpenHome App 連它試。
//!
//! `cargo run -p rondo-lumin --features fake --bin fake-lumin -- [--name 名字] [--ip 位址] [--speed 倍率] [--no-volume] [--standby] [--remote 埠] [--udn 編號]`
//!
//! 開著時在這裡打字出毛病：`stop` 播完一首就停、`ok` 恢復、`refuse 10` 斷線十秒、`reboot 5` 重開、
//! `slow 3` 每個動作慢三秒、`clear` 別人清掉清單、`pause` 別人按暫停、`now` 看現在、`quit`。

use lumin::fake::{Config, Fake, Halt, Other};
use std::time::Duration;

fn main() {
    let mut cfg = Config { ssdp: Some(1900), keep: false, remote: lumin::remote::PORT, ..Config::default() };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut next = || args.next().unwrap_or_else(|| quit(&format!("{a} 後面要有東西")));
        match a.as_str() {
            "--name" => cfg.name = next(),
            "--ip" => cfg.ip = next().parse().unwrap_or_else(|_| quit("位址看不懂")),
            "--speed" => cfg.speed = next().parse().unwrap_or_else(|_| quit("倍率看不懂")),
            "--no-volume" => cfg.volume = false,
            "--standby" => cfg.standby = true,
            // 同時開好幾台時給 0，不會搶同一個 UDP 埠
            "--remote" => cfg.remote = next().parse().unwrap_or_else(|_| quit("埠看不懂")),
            // 重開後還是同一台，或冒充別台
            "--udn" => cfg.udn = Some(next()),
            _ => quit("只有 --name、--ip、--speed、--no-volume、--standby、--remote、--udn"),
        }
    }
    // 沒有指定就用區域網路的位址，別台才連得到
    if cfg.ip.is_loopback() {
        let all = if_addrs::get_if_addrs().unwrap_or_default().into_iter().filter_map(|i| match i.ip() {
            std::net::IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
            _ => None,
        });
        let lan = all.min_by_key(|ip| !ip.is_private());
        cfg.ip = lan.unwrap_or(cfg.ip);
    }
    let fake = Fake::start(cfg).unwrap_or_else(|e| quit(&format!("開不起來：{e}")));
    println!("{}", fake.url());
    let mut line = String::new();
    while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
        let mut p = line.split_whitespace();
        let (what, n) = (p.next().unwrap_or_default(), p.next().and_then(|n| n.parse().ok()).unwrap_or(5));
        let time = Duration::from_secs(n);
        match what {
            "stop" => fake.faults(|f| f.halt = Some(Halt::End)),
            "ok" => fake.faults(|f| *f = Default::default()),
            "refuse" => fake.refuse(time),
            "reboot" => fake.reboot(time, false),
            "slow" => fake.faults(|f| f.slow = time),
            "clear" => fake.others(Other::Clear),
            "pause" => fake.others(Other::Pause),
            "now" => println!("{:#?}", fake.now()),
            "quit" => return,
            _ => println!("stop ok refuse reboot slow clear pause now quit"),
        }
        line.clear();
    }
    // 沒有鍵盤（放背景跑）就一直開著
    loop {
        std::thread::park();
    }
}

fn quit(why: &str) -> ! {
    eprintln!("{why}");
    std::process::exit(2)
}
