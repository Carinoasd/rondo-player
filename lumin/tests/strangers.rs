//! 網路上會亂回答的裝置：指到別台的描述檔網址不去拿、照抄編號的不會被當成原本那一台、名字與編號截短。
#![cfg(feature = "fake")]

use lumin::fake::{Config, Fake};
use lumin::http::Url;
use lumin::{ssdp, Device, Error};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, UdpSocket};

const A: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
const B: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);

/// 每收到一次尋找，就從各個位址回各自的描述檔網址
async fn town(all: Vec<(Ipv4Addr, String)>) -> ssdp::Search {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let std::net::SocketAddr::V4(to) = s.local_addr().unwrap() else { unreachable!() };
    tokio::spawn(async move {
        let mut b = [0; 2048];
        loop {
            let Ok((_, from)) = s.recv_from(&mut b).await else { continue };
            for (ip, url) in &all {
                let me = UdpSocket::bind((*ip, 0)).await.unwrap();
                let _ = me.send_to(format!("HTTP/1.1 200 OK\r\nLOCATION: {url}\r\n\r\n").as_bytes(), from).await;
            }
        }
    });
    ssdp::Search { wait: Duration::from_millis(500), read: Duration::from_secs(1), to, from: vec![Ipv4Addr::LOCALHOST] }
}

fn fake(ip: Ipv4Addr, udn: Option<&str>) -> Fake {
    Fake::start(Config { ip, udn: udn.map(str::to_string), ..Config::default() }).unwrap()
}

/// 描述檔只向回答的那一台拿：不替別人去敲別台的門
#[tokio::test]
async fn never_knocks_on_someone_elses_door() {
    let l = TcpListener::bind((B, 0)).await.unwrap();
    let door = format!("http://{}/cgi-bin/admin?action=reboot", l.local_addr().unwrap());
    let knocks = Arc::new(Mutex::new(0));
    let n = knocks.clone();
    tokio::spawn(async move {
        while l.accept().await.is_ok() {
            *n.lock().unwrap() += 1;
        }
    });
    let good = fake(A, None);
    let s = town(vec![(A, door.clone()), (Ipv4Addr::LOCALHOST, door), (A, good.url())]).await;
    assert_eq!(ssdp::find(&s).await.len(), 1);
    // 直接指定位址時也一樣
    assert_eq!(ssdp::at("127.0.0.2", &s).await.unwrap().udn, good.udn());
    assert_eq!(ssdp::at("127.0.0.3", &s).await.unwrap_err(), Error::Timeout);
    assert_eq!(*knocks.lock().unwrap(), 0);
}

/// 只找回原本的位址；埠可以換。照抄編號的先回答也沒有用，但說得出它在哪裡
#[tokio::test]
async fn comes_back_to_the_same_address_only() {
    let real = fake(A, None);
    let copy = fake(B, Some(real.udn()));
    let old = Url::parse(&real.url()).unwrap();
    let other = Mutex::new(Vec::new());
    let back = async |s: &ssdp::Search| ssdp::back(real.udn(), &old, s, |d| other.lock().unwrap().push(d.ip)).await;
    let s = town(vec![(B, copy.url()), (A, real.url())]).await;
    let t = Instant::now();
    assert_eq!(back(&s).await.unwrap().ip, A);
    assert!(t.elapsed() < Duration::from_millis(400) && other.lock().unwrap().is_empty(), "還在的話不必找");
    real.reboot(Duration::from_millis(50), true);
    loop {
        // 還沒開回來的時候埠是 0
        if let Some(u) = Url::parse(&real.url()).filter(|u| *u != old) {
            if Device::open(&u, Duration::from_secs(1)).await.is_ok() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let s = town(vec![(B, copy.url()), (A, real.url())]).await;
    let d = back(&s).await.unwrap();
    assert_eq!((d.ip, d.location.to_string()), (A.into(), real.url()));
    real.refuse(Duration::from_secs(60));
    other.lock().unwrap().clear();
    assert!(back(&s).await.is_none());
    assert_eq!(other.lock().unwrap().first(), Some(&B.into()));
    // 兩台都列得出來
    let all = [fake(A, Some("uuid:x")), fake(B, Some("uuid:x"))];
    let s = town(vec![(A, all[0].url()), (B, all[1].url())]).await;
    assert_eq!(ssdp::find(&s).await.len(), 2);
}

/// 上次的網址沒有回答、也不說不行（關機的機器就是這樣）：不等它，同時在網路上找
#[tokio::test]
async fn a_silent_old_address_does_not_hold_the_search() {
    let l = TcpListener::bind((A, 0)).await.unwrap();
    let old = Url::parse(&format!("http://{}/x", l.local_addr().unwrap())).unwrap();
    let real = fake(A, None);
    let s = ssdp::Search { read: Duration::from_secs(20), ..town(vec![(A, real.url())]).await };
    let t = Instant::now();
    assert!(ssdp::back(real.udn(), &old, &s, |_| {}).await.is_some());
    assert!(t.elapsed() < Duration::from_secs(5));
}

fn read(udn: &str, name: &str) -> lumin::Result<Device> {
    let xml = format!("<root><device><UDN>{udn}</UDN><friendlyName>{name}</friendlyName><modelName>{name}</modelName><serviceList><service><serviceType>urn:av-openhome-org:service:Playlist:1</serviceType><controlURL>/c</controlURL></service></serviceList></device></root>");
    Device::read(&Url::parse("http://192.168.1.9:4000/d.xml").unwrap(), xml.as_bytes(), A.into(), A.into())
}

#[test]
fn names_are_short_and_plain() {
    let d = read("uuid:1", &format!("\u{202e}客\u{200f}廳\u{9} U2{}", "長".repeat(400_000))).unwrap();
    assert!(d.name.starts_with("客廳 U2長") && d.name.chars().count() == 60 && d.model == d.name, "{}", d.name);
    assert_eq!(read("uuid:1", "Living Room 🎵 é").unwrap().name, "Living Room 🎵 é");
    assert_eq!(read("uuid:4c494d49-e43e-40c3-8fb1-eaf2016d0c72", "a").unwrap().udn, "uuid:4c494d49-e43e-40c3-8fb1-eaf2016d0c72");
    assert_eq!(read("", "a").unwrap().udn, "http://192.168.1.9:4000/d.xml");
    for odd in ["uuid:a b", "uuid:a&#10;b", "uuid:&quot;", "uuid:'", "uuid:編號", &"x".repeat(201)] {
        assert_eq!(read(odd, "a").unwrap_err(), Error::Bad("裝置的編號"), "{odd}");
    }
}
