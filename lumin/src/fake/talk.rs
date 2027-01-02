//! 說話的部分：裝置描述、SOAP、SSDP、UDP 指令。

use super::web::{lock, reply, Ask};
use super::{Asleep, Call, Like, Shared, State};
use crate::remote::Key;
use crate::xml::{self, escape};
use crate::Transport;
use base64::Engine;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::BufReader;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinSet;

/// 服務、版本、動作與參數。照 ohNet 的 `OpenHome/Net/Service/Upnp/OpenHome/*.xml`（b6236ad）；
/// `<` 是送進來的，`>` 是回出去的
const SERVICES: [(&str, u8, &str); 5] = [
    (
        "Product",
        1,
        "Manufacturer >Name:string >Info:string >Url:string >ImageUri:string
Model >Name:string >Info:string >Url:string >ImageUri:string
Product >Room:string >Name:string >Info:string >Url:string >ImageUri:string
Standby >Value:boolean
SetStandby <Value:boolean
SourceCount >Value:ui4
SourceXml >Value:string
SourceIndex >Value:ui4
SetSourceIndex <Value:ui4
SetSourceIndexByName <Value:string
Source <Index:ui4 >SystemName:string >Type:string >Name:string >Visible:boolean
Attributes >Value:string
SourceXmlChangeCount >Value:ui4",
    ),
    (
        "Playlist",
        1,
        "Play
Pause
Stop
Next
Previous
SetRepeat <Value:boolean
Repeat >Value:boolean
SetShuffle <Value:boolean
Shuffle >Value:boolean
SeekSecondAbsolute <Value:ui4
SeekSecondRelative <Value:i4
SeekId <Value:ui4
SeekIndex <Value:ui4
TransportState >Value:string
Id >Value:ui4
Read <Id:ui4 >Uri:string >Metadata:string
ReadList <IdList:string >TrackList:string
Insert <AfterId:ui4 <Uri:string <Metadata:string >NewId:ui4
DeleteId <Value:ui4
DeleteAll
TracksMax >Value:ui4
IdArray >Token:ui4 >Array:bin.base64
IdArrayChanged <Token:ui4 >Value:boolean
ProtocolInfo >Value:string",
    ),
    ("Time", 1, "Time >TrackCount:ui4 >Duration:ui4 >Seconds:ui4"),
    (
        "Info",
        1,
        "Counters >TrackCount:ui4 >DetailsCount:ui4 >MetatextCount:ui4
Track >Uri:string >Metadata:string
Details >Duration:ui4 >BitRate:ui4 >BitDepth:ui4 >SampleRate:ui4 >Lossless:boolean >CodecName:string
Metatext >Value:string",
    ),
    (
        "Volume",
        1,
        "Characteristics >VolumeMax:ui4 >VolumeUnity:ui4 >VolumeSteps:ui4 >VolumeMilliDbPerStep:ui4 >BalanceMax:ui4 >FadeMax:ui4
SetVolume <Value:ui4
VolumeInc
VolumeDec
Volume >Value:ui4
SetBalance <Value:i4
Balance >Value:i4
SetFade <Value:i4
Fade >Value:i4
SetMute <Value:boolean
Mute >Value:boolean
VolumeLimit >Value:ui4",
    ),
];

/// U2 規格上寫的（<https://www.luminmusic.com/lumin-u2.html>）；真機的 ProtocolInfo 沒看過
const FORMATS: [&str; 14] = [
    "audio/flac", "audio/x-flac", "audio/wav", "audio/x-wav", "audio/wave", "audio/aiff", "audio/x-aiff", "audio/mpeg", "audio/mp3",
    "audio/x-m4a", "audio/alac", "audio/dsf", "audio/x-dsf", "audio/dff",
];

const SOURCES: [(&str, &str); 3] = [("Playlist", "Playlist"), ("Radio", "Radio"), ("Analog", "Analog")];

/// 錯誤編號與說明。八百多的是 OpenHome 自己的（ohPipeline d293985 的 `ProviderPlaylist.cpp`、
/// `ProviderVolume.cpp`），其他照 UPnP。upmpdcli 不管什麼都是 501
type Fault = (u32, &'static str);
const ARGS: Fault = (402, "Invalid Args");
const FAILED: Fault = (501, "Action Failed");
const NO_ID: Fault = (800, "Id not found");
const NO_SEEK: Fault = (803, "Seek failed");
const LOUD: Fault = (811, "Volume invalid");
const ELSEWHERE: Fault = (409, "Action Conflict");
const FULL: Fault = (801, "Playlist full");

// ---------- HTTP ----------

/// 連不上的時候：真的把埠關掉，還是接了馬上掛斷。Windows 連一個關著的埠不會馬上失敗，系統會重試兩秒，
/// 這中間開回來就變成連上了；接了就掛斷，才會馬上知道連不上
const HANG_UP: bool = cfg!(windows);

/// 開著，但接了就掛斷
async fn hang_up(l: &TcpListener) {
    loop {
        if l.accept().await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

pub(super) async fn control(shared: &Arc<Shared>, tcp: TcpListener) {
    let mut tcp = Some(tcp);
    // 重開後換了埠，舊的那個
    let mut old = JoinSet::new();
    let mut conns = JoinSet::new();
    loop {
        let down = lock(&shared.state).down;
        if let Some(until) = down {
            // 關掉，連線的人會馬上被拒絕；說到一半的也斷
            if !HANG_UP {
                tcp = None;
            }
            conns.shutdown().await;
            shared.shut.store(true, Ordering::SeqCst);
            if Instant::now() < until {
                tokio::select! {
                    () = tokio::time::sleep_until(until.into()) => {}
                    () = shared.wake.notified() => {}
                    () = async { match &tcp { Some(l) => hang_up(l).await, None => std::future::pending().await } } => {}
                }
                continue;
            }
            if let Some(l) = tcp.take().filter(|_| *lock(&shared.port) == 0) {
                old.spawn(async move { hang_up(&l).await });
            }
        }
        let Some(l) = &tcp else {
            let (ip, port) = (lock(&shared.state).cfg.ip, *lock(&shared.port));
            match TcpListener::bind((ip, port)).await {
                Ok(l) => {
                    *lock(&shared.port) = l.local_addr().map_or(port, |a| a.port());
                    let mut s = lock(&shared.state);
                    if s.down == down {
                        s.down = None;
                    }
                    tcp = Some(l);
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
            continue;
        };
        tokio::select! {
            Ok((conn, _)) = l.accept() => {
                let shared = shared.clone();
                conns.spawn(async move { serve(&shared, conn).await });
            }
            () = shared.wake.notified() => {}
            Some(_) = conns.join_next() => {}
        }
    }
}

async fn serve(shared: &Shared, conn: TcpStream) {
    let mut conn = BufReader::new(conn);
    let Some(ask) = Ask::read(&mut conn).await else { return };
    let (chunked, slow) = {
        let s = lock(&shared.state);
        (s.cfg.chunked, s.faults.slow)
    };
    let xml = "Content-Type: text/xml; charset=\"utf-8\"\r\nServer: Linux/4 UPnP/1.1 fake-lumin/1\r\n";
    let base = format!("/{}/", shared.udn.replace(':', "-"));
    let rest = ask.path.strip_prefix(&base).unwrap_or_default().to_owned();
    if ask.method == "GET" {
        let found = match rest.strip_suffix(".xml") {
            Some("description") => Some(describe(shared)),
            Some(name) => SERVICES.iter().find(|s| s.0 == name).map(|s| scpd(s.2)),
            None => None,
        };
        let (status, body) = found.map_or((404, String::new()), |b| (200, b));
        let _ = reply(&mut conn, status, xml, body.as_bytes(), chunked).await;
        return;
    }
    let service = SERVICES.iter().find(|s| rest.strip_suffix("/control") == Some(s.0));
    let has_volume = lock(&shared.state).cfg.volume;
    let Some(service) = service.filter(|s| ask.method == "POST" && (s.0 != "Volume" || has_volume)) else {
        let _ = reply(&mut conn, if ask.method == "SUBSCRIBE" { 501 } else { 404 }, "", b"", false).await;
        return;
    };
    if let Some((_, action)) = ask.header("soapaction").and_then(|h| h.trim_matches('"').split_once('#')) {
        lock(&shared.state).came.push(action.into());
    }
    // 等零秒在 Windows 上也要等到下一次時鐘，約 16 毫秒
    if !slow.is_zero() {
        tokio::time::sleep(slow).await;
    }
    let kind = kind(service.0, service.1);
    let (action, done, lost) = {
        let mut s = lock(&shared.state);
        let (action, done) = hear(&mut s, service, &kind, &ask);
        let lost = s.faults.lost > 0;
        s.faults.lost = s.faults.lost.saturating_sub(1);
        (action, done, lost)
    };
    if lost {
        return;
    }
    let (status, body) = match done {
        Ok(out) => {
            let out: String = out.iter().map(|(k, v)| format!("<{k}>{}</{k}>", escape(v))).collect();
            (200, format!("<u:{action}Response xmlns:u=\"{kind}\">{out}</u:{action}Response>"))
        }
        Err((code, text)) => (
            500,
            format!(
                "<s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail>\
                 <UPnPError xmlns=\"urn:schemas-upnp-org:control-1-0\"><errorCode>{code}</errorCode>\
                 <errorDescription>{text}</errorDescription></UPnPError></detail></s:Fault>"
            ),
        ),
    };
    let body = format!(
        "<?xml version=\"1.0\"?>\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>{body}</s:Body></s:Envelope>"
    );
    let _ = reply(&mut conn, status, xml, body.as_bytes(), chunked).await;
}

fn kind(name: &str, version: u8) -> String {
    format!("urn:av-openhome-org:service:{name}:{version}")
}

fn describe(shared: &Shared) -> String {
    let cfg = lock(&shared.state).cfg.clone();
    let mut list = String::new();
    for (name, version, _) in SERVICES.iter().filter(|s| cfg.volume || s.0 != "Volume") {
        // 相對的網址，像真的那樣
        list.push_str(&format!(
            "<service><serviceType>{}</serviceType><serviceId>urn:av-openhome-org:serviceId:{name}</serviceId>\
             <SCPDURL>{name}.xml</SCPDURL><controlURL>{name}/control</controlURL><eventSubURL>{name}/event</eventSubURL></service>\n",
            kind(name, *version)
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root xmlns=\"urn:schemas-upnp-org:device-1-0\"><specVersion><major>1</major>\
         <minor>1</minor></specVersion><device><deviceType>urn:av-openhome-org:device:Source:1</deviceType>\
         <friendlyName>{}</friendlyName><manufacturer>{}</manufacturer><modelName>{}</modelName><modelNumber>1</modelNumber>\
         <UDN>{}</UDN><serviceList>\n{list}</serviceList></device></root>",
        escape(&cfg.name),
        escape(&cfg.maker),
        escape(&cfg.model),
        shared.udn
    )
}

fn scpd(spec: &str) -> String {
    let (mut acts, mut vars) = (String::new(), Vec::new());
    for l in spec.lines() {
        let mut p = l.split(' ');
        let action = p.next().unwrap_or_default();
        acts.push_str(&format!("<action><name>{action}</name><argumentList>"));
        for (io, name, ty) in p.filter_map(arg) {
            let var = format!("A_ARG_{action}_{name}");
            acts.push_str(&format!(
                "<argument><name>{name}</name><direction>{}</direction><relatedStateVariable>{var}</relatedStateVariable></argument>",
                if io == '<' { "in" } else { "out" }
            ));
            vars.push(format!("<stateVariable sendEvents=\"no\"><name>{var}</name><dataType>{ty}</dataType></stateVariable>"));
        }
        acts.push_str("</argumentList></action>");
    }
    format!(
        "<?xml version=\"1.0\"?><scpd xmlns=\"urn:schemas-upnp-org:service-1-0\"><specVersion><major>1</major><minor>0</minor>\
         </specVersion><actionList>{acts}</actionList><serviceStateTable>{}</serviceStateTable></scpd>",
        vars.concat()
    )
}

fn arg(s: &str) -> Option<(char, &str, &str)> {
    let (name, ty) = s.get(1..)?.split_once(':')?;
    Some((s.chars().next()?, name, ty))
}

// ---------- 動作 ----------

type Out = Result<Vec<(&'static str, String)>, Fault>;

/// 檢查參數、記下來、去做
fn hear(s: &mut State, service: &(&'static str, u8, &str), kind: &str, ask: &Ask) -> (String, Out) {
    let head = ask.header("soapaction").unwrap_or_default().trim_matches('"').to_owned();
    let Some((k, action)) = head.split_once('#') else { return ("Invalid".into(), Err((401, "Invalid Action"))) };
    let spec = service.2.lines().find(|l| l.split(' ').next() == Some(action));
    let Some(spec) = spec.filter(|_| k == kind) else { return (action.into(), Err((401, "Invalid Action"))) };
    let body = xml::parse(&ask.body).ok();
    let Some(it) = body.as_ref().and_then(|b| b.child("Body")).and_then(|b| b.child(action)) else {
        return (action.into(), Err(ARGS));
    };
    let args: Vec<(String, String)> = it.kids.iter().map(|k| (k.name.clone(), k.text.clone())).collect();
    s.calls.push(Call { service: service.0.into(), action: action.into(), args: args.clone() });
    // 名字、順序、型別都要對
    let want: Vec<_> = spec.split(' ').skip(1).filter_map(arg).filter(|a| a.0 == '<').collect();
    let fits = want.len() == args.len()
        && want.iter().zip(&args).all(|((_, name, ty), (k, v))| {
            name == k
                && match *ty {
                    "ui4" => v.parse::<u32>().is_ok(),
                    "i4" => v.parse::<i32>().is_ok(),
                    "boolean" => ["0", "1", "true", "false"].contains(&v.as_str()),
                    _ => true,
                }
        });
    if !fits {
        return (action.into(), Err(ARGS));
    }
    let v: Vec<&str> = args.iter().map(|a| a.1.as_str()).collect();
    let mut done = act(s, service.0, action, &v);
    if let (Err((code, _)), Like::Upmpdcli) = (&done, s.cfg.like) {
        if *code >= 800 {
            done = Err(FAILED);
        }
    }
    (action.into(), done)
}

fn act(s: &mut State, service: &str, action: &str, v: &[&str]) -> Out {
    let n = |i: usize| v.get(i).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    let on = |i: usize| matches!(v.get(i), Some(&"1" | &"true"));
    let flag = |b: bool| if b { "1".to_owned() } else { "0".to_owned() };
    let one = |x: String| Ok(vec![("Value", x)]);
    let ok = |b: bool, e: Fault| if b { Ok(Vec::new()) } else { Err(e) };
    let asleep = s.standby && s.faults.asleep == Asleep::Fails;
    let active = s.source == 0;
    let mpd = s.cfg.like == Like::Upmpdcli;
    if mpd && !active && service == "Playlist" && ["Id", "Next", "Previous", "Repeat", "Shuffle", "SetRepeat", "SetShuffle"].contains(&action) {
        return Err(ELSEWHERE);
    }
    if service == "Playlist" && ["Play", "SeekId", "SeekIndex"].contains(&action) {
        if asleep {
            return Err(FAILED);
        }
        // 叫它播就會自己切過來；upmpdcli 切回來會重新編號，拿舊編號來的照位置對
        let old = s.deck.at(n(0)).filter(|_| action == "SeekId");
        s.pick(0);
        if let (Some(i), "SeekId") = (old, action) {
            let id = s.deck.items[i].id;
            s.wake();
            s.deck.start(id);
            return Ok(Vec::new());
        }
        s.wake();
    }
    match (service, action) {
        ("Product", "Manufacturer") => Ok(about(&s.cfg.maker)),
        ("Product", "Model") => Ok(about(&s.cfg.model)),
        ("Product", "Product") => Ok([vec![("Room", "Main Room".to_owned())], about(&s.cfg.name)].concat()),
        ("Product", "Standby") => one(flag(s.standby)),
        ("Product", "SetStandby") => {
            if !s.faults.deaf {
                s.sleep(on(0));
            }
            Ok(Vec::new())
        }
        ("Product", "SourceCount") => one(SOURCES.len().to_string()),
        ("Product", "SourceXml") => {
            let all: String = SOURCES
                .iter()
                .map(|(n, k)| format!("<Source><Name>{n}</Name><Type>{k}</Type><Visible>true</Visible><SystemName>{n}</SystemName></Source>"))
                .collect();
            one(format!("<SourceList>{all}</SourceList>"))
        }
        ("Product", "SourceIndex") => one(s.source.to_string()),
        ("Product", "SetSourceIndex") if (n(0) as usize) < SOURCES.len() => {
            s.pick(n(0) as usize);
            Ok(Vec::new())
        }
        ("Product", "SetSourceIndexByName") => match SOURCES.iter().position(|x| x.0 == v[0]) {
            Some(i) => {
                s.pick(i);
                Ok(Vec::new())
            }
            None => Err(ARGS),
        },
        ("Product", "Source") => {
            let (name, kind) = SOURCES.get(n(0) as usize).ok_or(ARGS)?;
            Ok(vec![("SystemName", (*name).into()), ("Type", (*kind).into()), ("Name", (*name).into()), ("Visible", "1".into())])
        }
        ("Product", "Attributes") => one("Info Time Volume".into()),
        ("Product", "SourceXmlChangeCount") => one("0".into()),

        ("Playlist", "Play") => {
            s.deck.play();
            Ok(Vec::new())
        }
        // 有的話前面就播了
        ("Playlist", "SeekId") => Err(NO_ID),
        ("Playlist", "SeekIndex") => {
            let id = s.deck.items.get(n(0) as usize).map(|i| i.id).ok_or((802, "Index not found"))?;
            s.deck.start(id);
            Ok(Vec::new())
        }
        ("Playlist", "Pause") => {
            s.deck.pause();
            Ok(Vec::new())
        }
        ("Playlist", "Stop") => {
            s.deck.stop();
            Ok(Vec::new())
        }
        ("Playlist", "Next" | "Previous") => ok(s.deck.skip(action == "Next") || !mpd, FAILED),
        ("Playlist", "SetRepeat") => {
            s.deck.repeat = on(0);
            Ok(Vec::new())
        }
        ("Playlist", "Repeat") => one(flag(s.view().repeat)),
        ("Playlist", "SetShuffle") => {
            s.deck.shuffle = on(0);
            Ok(Vec::new())
        }
        ("Playlist", "Shuffle") => one(flag(s.view().shuffle)),
        ("Playlist", "SeekSecondAbsolute") => ok(active && s.deck.seek(n(0)), NO_SEEK),
        ("Playlist", "SeekSecondRelative") => {
            let to = s.deck.pos as i64 + v[0].parse::<i64>().unwrap_or(0);
            ok(active && s.deck.seek(to.max(0) as u32), NO_SEEK)
        }
        ("Playlist", "TransportState") => one(format!("{:?}", if active { s.view().transport } else { Transport::Stopped })),
        ("Playlist", "Id") => one(s.view().id.unwrap_or(0).to_string()),
        ("Playlist", "Read") => {
            let i = s.deck.at(n(0)).ok_or(NO_ID)?;
            Ok(vec![("Uri", s.deck.items[i].uri.clone()), ("Metadata", s.deck.items[i].didl.clone())])
        }
        ("Playlist", "ReadList") => {
            let ids = v[0].split_whitespace().filter_map(|i| s.deck.at(i.parse().ok()?)).map(|i| &s.deck.items[i]);
            let all: String = ids
                .map(|i| format!("<Entry><Id>{}</Id><Uri>{}</Uri><Metadata>{}</Metadata></Entry>", i.id, escape(&i.uri), escape(&i.didl)))
                .collect();
            Ok(vec![("TrackList", format!("<TrackList>{all}</TrackList>"))])
        }
        ("Playlist", "Insert") => {
            if s.deck.items.len() >= s.faults.tracks_max.unwrap_or(s.cfg.tracks_max) as usize {
                return Err(FULL);
            }
            let t = crate::Track::read(v[2]).unwrap_or_default();
            if s.faults.reject.iter().any(|r| r.eq_ignore_ascii_case(&t.mime)) || mpd && t.url != v[1] {
                return Err(FAILED);
            }
            let id = s.deck.insert(n(0), v[1], v[2]).ok_or(NO_ID)?;
            Ok(vec![("NewId", id.to_string())])
        }
        ("Playlist", "DeleteId") => ok(s.deck.delete(n(0)), NO_ID),
        ("Playlist", "DeleteAll") => {
            s.deck.clear();
            Ok(Vec::new())
        }
        ("Playlist", "TracksMax") => one(s.faults.tracks_max.unwrap_or(s.cfg.tracks_max).to_string()),
        ("Playlist", "IdArray") => {
            let v = s.view();
            let all: Vec<u8> = v.ids.iter().flat_map(|i| i.to_be_bytes()).collect();
            let b64 = base64::engine::general_purpose::STANDARD.encode(all);
            Ok(vec![("Token", v.token.to_string()), ("Array", b64)])
        }
        ("Playlist", "IdArrayChanged") => one(flag((n(0) != s.view().token) != mpd)),
        ("Playlist", "ProtocolInfo") => {
            let all = FORMATS.iter().filter(|f| !s.faults.reject.iter().any(|r| r.eq_ignore_ascii_case(f)));
            one(all.map(|f| format!("http-get:*:{f}:*")).collect::<Vec<_>>().join(","))
        }

        ("Time", _) => {
            let v = s.view();
            let num = |x: f64| (x as u32).to_string();
            Ok(vec![("TrackCount", v.tracks.to_string()), ("Duration", num(v.length)), ("Seconds", num(v.pos))])
        }

        ("Info", "Counters") => Ok(vec![("TrackCount", s.deck.tracks.to_string()), ("DetailsCount", s.deck.tracks.to_string()), ("MetatextCount", "0".into())]),
        ("Info", "Track") => {
            let it = s.deck.current.and_then(|c| s.deck.at(c)).map(|i| &s.deck.items[i]);
            Ok(vec![("Uri", it.map(|i| i.uri.clone()).unwrap_or_default()), ("Metadata", it.map(|i| i.didl.clone()).unwrap_or_default())])
        }
        ("Info", "Details") => {
            let d = s.deck.details();
            Ok(vec![
                ("Duration", d.duration.to_string()),
                ("BitRate", d.bitrate.to_string()),
                ("BitDepth", d.bits.to_string()),
                ("SampleRate", d.rate.to_string()),
                ("Lossless", flag(d.lossless)),
                ("CodecName", d.codec),
            ])
        }
        ("Info", "Metatext") => one(String::new()),

        ("Volume", "Characteristics") => {
            let m = s.cfg.volume_max.to_string();
            Ok(vec![
                ("VolumeMax", m.clone()),
                ("VolumeUnity", m.clone()),
                ("VolumeSteps", m),
                ("VolumeMilliDbPerStep", "500".into()),
                ("BalanceMax", "0".into()),
                ("FadeMax", "0".into()),
            ])
        }
        ("Volume", "SetVolume") => {
            let fits = n(0) <= s.cfg.volume_max;
            if fits || mpd {
                s.volume = n(0).min(s.cfg.volume_max);
                s.mute = false;
            }
            ok(fits || mpd, LOUD)
        }
        ("Volume", "VolumeInc") => {
            s.volume = (s.volume + 1).min(s.cfg.volume_max);
            Ok(Vec::new())
        }
        ("Volume", "VolumeDec") => {
            s.volume = s.volume.saturating_sub(1);
            Ok(Vec::new())
        }
        ("Volume", "Volume") => {
            let (_, volume, mute) = s.seen();
            one(if mpd && mute { 0 } else { volume }.to_string())
        },
        ("Volume", "SetMute") => {
            s.mute = on(0);
            Ok(Vec::new())
        }
        ("Volume", "Mute") => one(flag(s.seen().2)),
        ("Volume", "VolumeLimit") => one(s.cfg.volume_max.to_string()),
        ("Volume", "Balance" | "Fade") => one("0".into()),
        ("Volume", "SetBalance" | "SetFade") => ok(v[0] == "0", ARGS),
        _ => Err(ARGS),
    }
}

fn about(name: &str) -> Vec<(&'static str, String)> {
    vec![("Name", name.into()), ("Info", String::new()), ("Url", String::new()), ("ImageUri", String::new())]
}

// ---------- UDP ----------

pub(super) async fn remote(shared: &Shared, s: UdpSocket) {
    let mut buf = [0; 64];
    loop {
        match s.recv(&mut buf).await {
            Ok(n) if !shared.down() => {
                if let Some(k) = Key::read(&buf[..n]) {
                    lock(&shared.state).press(k);
                }
            }
            Ok(_) => {}
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
}

/// `port` 是 1900 就真的加入多播，其他的只收單播
pub(super) fn ssdp_socket(ip: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let real = port == 1900;
    // 和別的裝置、系統的 SSDP 服務共用這個埠
    if real {
        s.set_reuse_address(true)?;
    }
    let at = if real { Ipv4Addr::UNSPECIFIED } else { ip };
    s.bind(&SocketAddr::from((at, port)).into())?;
    if real {
        s.join_multicast_v4(crate::ssdp::GROUP.ip(), &ip)?;
    }
    s.set_nonblocking(true)?;
    UdpSocket::from_std(s.into())
}

pub(super) async fn ssdp(shared: &Shared, s: UdpSocket) {
    let mut buf = [0; 2048];
    loop {
        let (n, from) = match s.recv_from(&mut buf).await {
            Ok(got) => got,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
        };
        let text = String::from_utf8_lossy(&buf[..n]);
        let mut lines = text.lines();
        if !lines.next().unwrap_or_default().starts_with("M-SEARCH * ") || shared.down() {
            continue;
        }
        let Some(st) = lines.filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case("st")).map(|(_, v)| v.trim()) else {
            continue;
        };
        let volume = lock(&shared.state).cfg.volume;
        // 有的真機也是分開的裝置才回 MediaRenderer；這台只回 OpenHome 的
        let mine = ["ssdp:all", "upnp:rootdevice", &shared.udn].contains(&st)
            || SERVICES.iter().filter(|x| volume || x.0 != "Volume").any(|x| kind(x.0, x.1) == st);
        if mine {
            tokio::time::sleep(Duration::from_millis(fastrand::u64(0..30))).await;
            let out = format!(
                "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nEXT:\r\nLOCATION: {}\r\nSERVER: Linux/4 UPnP/1.1 fake-lumin/1\r\nST: {st}\r\nUSN: {}::{st}\r\n\r\n",
                shared.url(),
                shared.udn
            );
            let _ = s.send_to(out.as_bytes(), from).await;
        }
    }
}
