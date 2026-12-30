//! 播放機回得奇怪的時候：HTTP、描述檔、SOAP、SSDP。

use lumin::http::Url;
use lumin::{ssdp, xml, Device, Error, Player, Transport};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

const WAIT: Duration = Duration::from_secs(2);

/// 每一次連線照順序回一段位元組就關；回傳網址與收到的要求。
/// `None` 是收下但永遠不回
async fn canned(replies: Vec<Option<Vec<u8>>>) -> (Url, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}/dev/description.xml", l.local_addr().unwrap())).unwrap();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = heard.clone();
    tokio::spawn(async move {
        for r in replies {
            let (mut c, _) = l.accept().await.unwrap();
            let mut all = Vec::new();
            let mut b = [0; 4096];
            // 讀到標頭與本文都齊了
            loop {
                let n = c.read(&mut b).await.unwrap();
                all.extend(&b[..n]);
                let text = String::from_utf8_lossy(&all).into_owned();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let want = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |n| n.parse().unwrap());
                if body.len() >= want {
                    log.lock().unwrap().push(text);
                    break;
                }
            }
            match r {
                Some(r) => {
                    let _ = c.write_all(&r).await;
                }
                None => std::future::pending().await,
            }
        }
    });
    (url, heard)
}

fn http(status: u16, head: &str, body: &str) -> Option<Vec<u8>> {
    Some(format!("HTTP/1.1 {status} X\r\n{head}\r\n{body}").into_bytes())
}

fn sized(status: u16, body: &str) -> Option<Vec<u8>> {
    http(status, &format!("Content-Length: {}\r\n", body.len()), body)
}

fn desc(extra: &str, services: &[(&str, &str)]) -> String {
    let all: String = services
        .iter()
        .map(|(k, c)| format!("<service><serviceType>urn:av-openhome-org:service:{k}</serviceType><controlURL>{c}</controlURL></service>"))
        .collect();
    format!("<root xmlns='urn:schemas-upnp-org:device-1-0'>{extra}<device><friendlyName>書房 &amp; U2</friendlyName><UDN>uuid:1</UDN><serviceList>{all}</serviceList></device></root>")
}

fn device(url: &Url, xml: &str) -> lumin::Result<Device> {
    let me = Ipv4Addr::LOCALHOST.into();
    Device::read(url, xml.as_bytes(), me, me)
}

fn at() -> Url {
    Url::parse("http://192.168.1.9:4000/a/b/description.xml?x=1").unwrap()
}

#[test]
fn urls() {
    let u = at();
    for (to, want) in [
        ("/c/play", "http://192.168.1.9:4000/c/play"),
        ("play", "http://192.168.1.9:4000/a/b/play"),
        ("http://192.168.1.9:5000/x", "http://192.168.1.9:5000/x"),
        ("HTTP://192.168.1.9/x", "http://192.168.1.9/x"),
        ("", "http://192.168.1.9:4000/a/b/"),
    ] {
        assert_eq!(u.join(to).unwrap().to_string(), want, "{to}");
    }
    for bad in ["https://x/", "file:///etc/passwd", "http://", "http://a b/", "http://u:p@h/", "http://h:99999/", "http://h/\r\nX: 1", "ftp"] {
        assert!(Url::parse(bad).is_none(), "{bad}");
    }
    assert_eq!(Url::parse("http://h").unwrap().path, "/");
    assert_eq!(Url::parse("http://h?a=1").unwrap().path, "/?a=1");
    assert!(u.join("a\r\nX: 1").is_none());
}

#[test]
fn descriptions() {
    let all = [("Playlist:1", "/p"), ("Product:3", "prod"), ("Time:1", "http://10.0.0.1:77/t")];
    let d = device(&at(), &desc("", &all)).unwrap();
    assert_eq!((d.name.as_str(), d.udn.as_str(), d.model.as_str()), ("書房 & U2", "uuid:1", ""));
    let to = |n: &str| d.service(n).unwrap().control.to_string();
    assert_eq!(to("Playlist"), "http://192.168.1.9:4000/p");
    // 相對的、新版的都認得；寫到別台去的只換主機
    assert_eq!(to("Product"), "http://192.168.1.9:4000/a/b/prod");
    assert_eq!(d.service("Product").unwrap().kind, "urn:av-openhome-org:service:Product:3");
    assert_eq!(to("Time"), "http://192.168.1.9:77/t");
    assert!(d.service("Volume").is_none() && d.service("Play").is_none() && !d.lumin());

    // URLBase：有寫就用，空的不管
    let d = device(&at(), &desc("<URLBase>http://192.168.1.9:8080/base/</URLBase>", &all)).unwrap();
    assert_eq!(d.service("Product").unwrap().control.to_string(), "http://192.168.1.9:8080/base/prod");
    let d = device(&at(), &desc("<URLBase> </URLBase>", &all)).unwrap();
    assert_eq!(d.service("Product").unwrap().control.to_string(), "http://192.168.1.9:4000/a/b/prod");

    // 沒有 Playlist 的不是我們要的，例如一般的 MediaRenderer
    assert_eq!(device(&at(), &desc("", &all[1..])).unwrap_err(), Error::Missing("Playlist"));
    // 服務包在裡面的裝置；名字沒寫就用外面的
    let inner = desc("", &all).replace("<friendlyName>書房 &amp; U2</friendlyName>", "").replace("xmlns='urn:schemas-upnp-org:device-1-0'", "");
    let inner = inner.trim_start_matches("<root >").trim_end_matches("</root>");
    let d = device(&at(), &format!("<root><device><friendlyName>外</friendlyName><manufacturer>LUMIN</manufacturer><deviceList>{inner}</deviceList></device></root>")).unwrap();
    assert_eq!((d.name.as_str(), d.udn.as_str(), d.lumin()), ("外", "uuid:1", true));
}

#[test]
fn odd_xml() {
    let get = |s: &str| xml::parse(s.as_bytes());
    // BOM、前後空白、後面接著垃圾、前綴、CDATA、字元編號
    let n = get("\u{feff}\r\n <?xml version='1.0'?><!-- x --><a:r b:k='1 &amp; 2'><a:v><![CDATA[<x>]]> &#x6F22;&#23383; &lt;</a:v><e/></a:r>\0\0junk").unwrap();
    assert_eq!((n.name.as_str(), n.attr("k"), n.get("v"), n.get("e"), n.get("no")), ("r", Some("1 & 2"), "<x> 漢字 <", "", ""));
    // 沒有跳脫的 &
    assert_eq!(get("<r><v>AT&T & co</v></r>").unwrap().get("v"), "AT&T & co");
    // 自訂與外部的實體不展開、不去讀
    let evil = "<!DOCTYPE r [<!ENTITY a 'aaaa'><!ENTITY x SYSTEM 'file:///etc/passwd'>]><r><v>&a;&x;</v></r>";
    assert_eq!(get(evil).unwrap().get("v"), "&a;&x;");
    // 沒寫完、不是 XML、對不上、太深
    for bad in ["", "   ", "hello", "<r><v>", "<r></x>", "<r"] {
        assert!(get(bad).is_err(), "{bad}");
    }
    assert_eq!(get(&"<a>".repeat(100_000)).unwrap_err(), Error::TooBig);
    assert!(xml::parse(b"<r>\xff\xfe</r>").is_ok());
}

#[tokio::test]
async fn http_shapes() {
    let xml = desc("", &[("Playlist:1", "/p")]);
    let chunk = |s: &str| format!("{:x};ext=1\r\n{s}\r\n", s.len());
    let (a, b) = xml.split_at(40);
    let good = [
        sized(200, &xml),
        http(200, "Transfer-Encoding: CHUNKED\r\n", &format!("{}{}0\r\n\r\n", chunk(a), chunk(b))),
        // 沒寫長度，關掉就是結束
        http(200, "", &xml),
        Some([b"HTTP/1.1 100 Continue\r\n\r\n".to_vec(), sized(200, &xml).unwrap()].concat()),
        // 只有 \n 的換行、標頭大小寫
        Some(format!("HTTP/1.0 200 OK\ncontent-LENGTH:{}\n\n{xml}", xml.len()).into_bytes()),
    ];
    let n = good.len();
    let (url, heard) = canned(good.into()).await;
    for i in 0..n {
        let d = Device::open(&url, WAIT).await.unwrap_or_else(|e| panic!("第 {i} 種：{e}"));
        assert_eq!((d.udn.as_str(), d.ip), ("uuid:1", Ipv4Addr::LOCALHOST.into()));
    }
    assert!(heard.lock().unwrap()[0].starts_with("GET /dev/description.xml HTTP/1.1\r\nHost: 127.0.0.1:"));

    let bad = [
        (sized(404, ""), Error::Http(404)),
        (http(200, "Content-Length: 99999999999\r\n", ""), Error::TooBig),
        (http(200, "Content-Length: x\r\n", ""), Error::Bad("Content-Length")),
        (http(200, "Content-Length: 500\r\n", "<root>"), Error::Net(std::io::ErrorKind::UnexpectedEof)),
        (http(200, "Transfer-Encoding: chunked\r\n", "fffffff\r\n"), Error::TooBig),
        (http(200, "Transfer-Encoding: chunked\r\n", "zz\r\n"), Error::Bad("chunked")),
        (http(200, "", &"x".repeat(600 * 1024)), Error::TooBig),
        (http(200, &format!("X: {}\r\n", "x".repeat(70_000)), ""), Error::TooBig),
        (Some(b"SSH-2.0-x\r\n".to_vec()), Error::Bad("不是 HTTP")),
        (Some(Vec::new()), Error::Net(std::io::ErrorKind::UnexpectedEof)),
        (sized(200, "<html><body></body></html>"), Error::Bad("裝置描述沒有 device")),
    ];
    let (url, _) = canned(bad.iter().map(|b| b.0.clone()).collect()).await;
    for (i, (_, want)) in bad.iter().enumerate() {
        assert_eq!(Device::open(&url, WAIT).await.unwrap_err(), *want, "第 {i} 種");
    }
}

#[tokio::test]
async fn too_slow_and_gone() {
    let (url, _) = canned(vec![None]).await;
    let t = Instant::now();
    let e = Device::open(&url, Duration::from_millis(300)).await.unwrap_err();
    assert!(e == Error::Timeout && e.lost() && t.elapsed() < Duration::from_secs(2), "{e}");
    // 沒有人聽的埠
    let port = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
    let gone = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    let e = Device::open(&gone, WAIT).await.unwrap_err();
    assert!(e.lost(), "{e}");
}

fn soap(action: &str, inner: &str) -> String {
    format!("<?xml version=\"1.0\"?><SOAP-ENV:Envelope xmlns:SOAP-ENV=\"http://schemas.xmlsoap.org/soap/envelope/\"><SOAP-ENV:Body><m:{action}Response xmlns:m=\"x\">{inner}</m:{action}Response></SOAP-ENV:Body></SOAP-ENV:Envelope>")
}

fn fault(code: &str) -> String {
    format!("<s:Envelope xmlns:s='x'><s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><e:UPnPError xmlns:e='y'><e:errorCode>{code}</e:errorCode><e:errorDescription>Playlist full</e:errorDescription></e:UPnPError></detail></s:Fault></s:Body></s:Envelope>")
}

async fn player(replies: Vec<Option<Vec<u8>>>) -> (Player, Arc<Mutex<Vec<String>>>) {
    let (url, heard) = canned(replies).await;
    let all = ["Playlist:1", "Product:2", "Time:1", "Info:1"].map(|k| (k, "/ctl"));
    let mut d = device(&url, &desc("", &all)).unwrap();
    d.ip = Ipv4Addr::LOCALHOST.into();
    (Player::new(d).wait(WAIT), heard)
}

#[tokio::test]
async fn says_it_right() {
    let ok = |a: &str, x: &str| sized(200, &soap(a, x));
    let (p, heard) = player(vec![ok("Insert", "<NewId>77</NewId>"), ok("SetStandby", "")]).await;
    assert_eq!(p.insert(5, "http://h/a?b=1&c=2", "<DIDL-Lite>&amp;</DIDL-Lite>").await.unwrap(), 77);
    p.set_standby(false).await.unwrap();
    let heard = heard.lock().unwrap();
    let ask = &heard[0];
    assert!(ask.starts_with("POST /ctl HTTP/1.1\r\n"), "{ask}");
    assert!(ask.contains("SOAPACTION: \"urn:av-openhome-org:service:Playlist:1#Insert\"\r\n"), "{ask}");
    // 參數的名字與順序照服務定義，DIDL 整份再跳脫一次
    assert!(ask.contains("<u:Insert xmlns:u=\"urn:av-openhome-org:service:Playlist:1\"><AfterId>5</AfterId><Uri>http://h/a?b=1&amp;c=2</Uri><Metadata>&lt;DIDL-Lite&gt;&amp;amp;&lt;/DIDL-Lite&gt;</Metadata></u:Insert>"), "{ask}");
    // 版本照它自己寫的
    assert!(heard[1].contains("service:Product:2#SetStandby\"") && heard[1].contains("<Value>0</Value>"), "{}", heard[1]);
}

#[tokio::test]
async fn odd_answers() {
    let ok = |a: &str, x: &str| sized(200, &soap(a, x));
    let state = |s: &str| ok("TransportState", &format!("<Value>{s}</Value>"));
    let (p, _) = player(vec![
        state("Playing"),
        state(" BUFFERING "),
        state("Waiting"),
        state(""),
        ok("Id", "<Value>0</Value>"),
        ok("Id", "<Value>-1</Value>"),
        ok("Id", "<Value/>"),
        ok("Id", "<Value>abc</Value>"),
        ok("Id", ""),
        ok("Standby", "<Value>true</Value>"),
        ok("Time", "<Seconds>3.9</Seconds><Duration>200</Duration><TrackCount>2</TrackCount>"),
        ok("IdArray", "<Token>1</Token><Array>\nAAAA\nBw==\n</Array>"),
        ok("IdArray", "<Token>1</Token><Array/>"),
        ok("SourceXml", "<Value>&lt;SourceList>&lt;Source>&lt;Name>A&amp;amp;B&lt;/Name>&lt;Type>Playlist&lt;/Type>&lt;Visible>0&lt;/Visible>&lt;/Source>&lt;/SourceList></Value>"),
    ])
    .await;
    assert_eq!(p.transport().await, Ok(Transport::Playing));
    assert_eq!(p.transport().await, Ok(Transport::Buffering));
    assert_eq!(p.transport().await, Ok(Transport::Buffering));
    assert_eq!(p.transport().await, Err(Error::Bad("TransportState")));
    for _ in 0..3 {
        assert_eq!(p.id().await, Ok(None));
    }
    assert_eq!(p.id().await, Err(Error::Bad("不是數字")));
    assert_eq!(p.id().await, Err(Error::Bad("少了參數")));
    assert_eq!(p.standby().await, Ok(true));
    let t = p.time().await.unwrap();
    assert_eq!((t.seconds, t.duration, t.tracks), (3, 200, 2));
    assert_eq!(p.ids().await, Ok((1, vec![7])));
    assert_eq!(p.ids().await, Ok((1, vec![])));
    let s = p.sources().await.unwrap();
    assert_eq!((s[0].name.as_str(), s[0].visible), ("A&B", false));
    // 沒有這個服務：不連線就說沒有
    assert!(!p.has("Volume"));
    assert_eq!(p.volume().await, Err(Error::Missing("Volume")));
}

#[tokio::test]
async fn errors() {
    let full = Error::Upnp { code: 801, text: "Playlist full".into() };
    let cases = [
        (sized(500, &fault("801")), full.clone()),
        // 錯誤卻寫 200
        (sized(200, &fault("801")), full.clone()),
        // 錯誤又用 chunked
        (http(500, "Transfer-Encoding: chunked\r\n", &format!("{:X}\r\n{}\r\n0\r\n\r\n", fault("801").len(), fault("801"))), full),
        (sized(500, &fault("oops")), Error::Http(500)),
        (sized(500, "<html>Internal Server Error"), Error::Http(500)),
        (sized(500, ""), Error::Http(500)),
        (sized(404, "<html></html>"), Error::Http(404)),
        (sized(200, "<html></html>"), Error::Bad("沒有回答")),
        // 答的是別的動作
        (sized(200, &soap("Play", "")), Error::Bad("沒有回答")),
        (sized(200, "not xml"), Error::Bad("XML 沒有寫完")),
    ];
    let (p, _) = player(cases.iter().map(|c| c.0.clone()).collect()).await;
    for (i, (_, want)) in cases.iter().enumerate() {
        let e = p.tracks_max().await.unwrap_err();
        assert_eq!(e, *want, "第 {i} 種");
        assert!(!e.lost());
    }
}

/// 一個只會照抄的 SSDP 回應者：收到什麼就回那些網址
async fn echo(locations: Vec<String>) -> (SocketAddrV4, Arc<Mutex<Vec<String>>>) {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let std::net::SocketAddr::V4(at) = s.local_addr().unwrap() else { unreachable!() };
    let heard = Arc::new(Mutex::new(Vec::new()));
    let log = heard.clone();
    tokio::spawn(async move {
        let mut b = [0; 2048];
        loop {
            let (n, from) = s.recv_from(&mut b).await.unwrap();
            log.lock().unwrap().push(String::from_utf8_lossy(&b[..n]).into_owned());
            for l in &locations {
                let _ = s.send_to(format!("HTTP/1.1 200 OK\r\nLOCATION: {l}\r\nST: x\r\n\r\n").as_bytes(), from).await;
            }
            let _ = s.send_to(b"garbage \xff", from).await;
        }
    });
    (at, heard)
}

#[tokio::test]
async fn searching() {
    let one = desc("", &[("Playlist:1", "/p")]);
    let two = one.replace("uuid:1", "uuid:2").replace("書房", "A");
    let av = desc("", &[]).replace("uuid:1", "uuid:3");
    // 每個網址只讀一次；讀不到的（第三個）會再試
    let (u1, h1) = canned(vec![sized(200, &one)]).await;
    let (u1b, _) = canned(vec![sized(200, &one)]).await;
    let (u2, _) = canned(vec![Some(Vec::new()), sized(200, &two)]).await;
    let (u3, h3) = canned(vec![sized(200, &av)]).await;
    let all = [&u1, &u1b, &u2, &u3].map(Url::to_string);
    let far = ["http://8.8.8.8/x".to_owned(), "http://example.com/x".into(), "https://127.0.0.1/".into()];
    let (to, heard) = echo([&all[..], &far].concat()).await;
    let s = ssdp::Search { wait: Duration::from_millis(1200), read: WAIT, to, from: vec![Ipv4Addr::LOCALHOST] };
    let t = Instant::now();
    let found = ssdp::find(&s).await;
    assert!(t.elapsed() < Duration::from_secs(3));
    let names: Vec<_> = found.iter().map(|d| (d.name.as_str(), d.udn.as_str())).collect();
    assert_eq!(names, [("A & U2", "uuid:2"), ("書房 & U2", "uuid:1")]);
    assert_eq!((h1.lock().unwrap().len(), h3.lock().unwrap().len()), (1, 1));
    let heard = heard.lock().unwrap();
    // 三種各送了好幾次
    for k in ["service:Product:1", "service:Playlist:1", "device:MediaRenderer:1"] {
        assert!(heard.iter().filter(|h| h.contains(&format!("{k}\r\n"))).count() >= 3, "{k}");
    }
    assert!(heard[0].starts_with("M-SEARCH * HTTP/1.1\r\n") && heard[0].contains("MAN: \"ssdp:discover\"\r\nMX: 1\r\n") && heard[0].ends_with("\r\n\r\n"));
}

#[tokio::test]
async fn by_address() {
    let one = desc("", &[("Playlist:1", "/p")]);
    let page = sized(200, "<html></html>");
    let (u, _) = canned(vec![sized(200, &one), page, sized(200, &one), sized(200, &one)]).await;
    let (to, _) = echo(vec![u.to_string()]).await;
    let s = ssdp::Search { wait: Duration::from_millis(500), read: WAIT, to, from: vec![Ipv4Addr::LOCALHOST] };
    // 描述檔的網址直接開；別的網頁就用那個位址找；IP 也行
    for place in [u.to_string(), u.to_string(), " 127.0.0.1 ".into()] {
        assert_eq!(ssdp::at(&place, &s).await.unwrap().udn, "uuid:1", "{place}");
    }
    assert_eq!(ssdp::at("https://127.0.0.1/", &s).await.unwrap_err(), Error::Bad("網址"));
    assert_eq!(ssdp::at("", &s).await.unwrap_err(), Error::Bad("位址"));
    // 沒有人回
    let (quiet, _) = echo(vec![]).await;
    let s = ssdp::Search { to: quiet, ..s };
    assert_eq!(ssdp::at("127.0.0.1", &s).await.unwrap_err(), Error::Timeout);
    assert_eq!(ssdp::find(&s).await, []);
}

/// 同一個網路上的任何裝置都能回答：名字再長、夾著換行，也只留一小段。
#[tokio::test]
async fn long_answers_are_cut() {
    let long = format!("U2\n&lt;img src=x&gt;{}", "長".repeat(100_000));
    let d = device(&at(), &desc("", &[("Playlist:1", "/p")]).replace("書房 &amp; U2", &long)).unwrap();
    assert!(d.name.starts_with("U2<img src=x>長") && d.name.chars().count() == 60, "{}", d.name.len());

    let parts = ["Duration", "BitRate", "BitDepth", "SampleRate", "Lossless"].map(|k| format!("<{k}>1</{k}>")).concat();
    let (p, _) = player(vec![sized(200, &soap("Details", &format!("{parts}<CodecName>{long}</CodecName>")))]).await;
    assert_eq!(p.details().await.unwrap().codec.chars().count(), 60);
}
