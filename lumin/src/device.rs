//! 裝置描述：這台叫什麼、有哪些服務、每個服務往哪裡說話。

use crate::http::{self, Url};
use crate::xml::{self, Node};
use crate::{Error, Result};
use std::net::IpAddr;
use std::time::Duration;

/// 描述檔最多多大。upmpdcli 的是 5 KB
const BIG: usize = 512 * 1024;
/// 名字、型號最多幾個字，編號最多多長。真的都短得多；描述檔是對方寫的，寫多長都有可能
const NAME: usize = 60;
const ID: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// 完整的類型，例如 `urn:av-openhome-org:service:Playlist:1`；SOAPACTION 要照它寫的
    pub kind: String,
    pub control: Url,
}

/// 一台有 OpenHome Playlist 的播放機。
/// 認同一台要用 `udn`：位址會被路由器換掉，重開後埠也可能不同
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// 描述檔的網址，存起來下次可以直接 [`Device::open`]
    pub location: Url,
    /// 播放機的位址。給它拿檔的網址只要認這個
    pub ip: IpAddr,
    /// 這台電腦在它那個網路上的位址。給它的網址就用這個，多張網卡時不會給錯
    pub local: IpAddr,
    /// `uuid:…`
    pub udn: String,
    /// 使用者取的名字，例如「Living Room」；沒寫時是型號
    pub name: String,
    pub maker: String,
    pub model: String,
    pub model_number: String,
    pub services: Vec<Service>,
}

impl Device {
    /// 讀描述檔。沒有 Playlist 服務的回 [`Error::Missing`]
    pub async fn open(location: &Url, wait: Duration) -> Result<Device> {
        let r = http::get(location, wait, BIG).await?;
        if r.status != 200 {
            return Err(Error::Http(r.status));
        }
        Device::read(location, &r.body, r.peer, r.local)
    }

    /// 讀已經拿到的描述檔
    pub fn read(location: &Url, body: &[u8], ip: IpAddr, local: IpAddr) -> Result<Device> {
        let root = xml::parse(body)?;
        // URLBase 是 UPnP 1.0 的，1.1 不用了，但有的還會寫
        let base = root.child("URLBase").and_then(|n| location.join(n.text.trim())).filter(|_| !root.get("URLBase").is_empty());
        let base = base.as_ref().unwrap_or(location);
        let top = root.child("device").ok_or(Error::Bad("裝置描述沒有 device"))?;
        let mut all = Vec::new();
        devices(top, &mut all);
        // 有 Playlist 的那一個才是我們要的；它可能包在另一個裝置裡
        let it = all.iter().find(|d| services(d, location, base).iter().any(|s| is(&s.kind, "Playlist")));
        let it = it.ok_or(Error::Missing("Playlist"))?;
        let mut list = services(it, location, base);
        for d in all.iter().filter(|d| !std::ptr::eq(**d, *it)) {
            list.extend(services(d, location, base));
        }
        let or = |name: &str| [it.get(name), top.get(name)].into_iter().find(|s| !s.is_empty()).unwrap_or_default().to_owned();
        let say = |name: &str| tidy(&or(name));
        let model = say("modelName");
        let name = say("friendlyName");
        // 沒寫的話用網址認
        let udn = Some(or("UDN")).filter(|u| !u.is_empty()).unwrap_or_else(|| location.to_string());
        if udn.len() > ID || !udn.bytes().all(|b| b.is_ascii_graphic() && !b"\"'<>\\`".contains(&b)) {
            return Err(Error::Bad("裝置的編號"));
        }
        Ok(Device {
            location: location.clone(),
            ip,
            local,
            udn,
            name: if name.is_empty() { model.clone() } else { name },
            maker: say("manufacturer"),
            model,
            model_number: say("modelNumber"),
            services: list,
        })
    }

    /// 找 OpenHome 的服務，不管第幾版（舊版的動作新版都有）
    pub fn service(&self, name: &str) -> Option<&Service> {
        self.services.iter().find(|s| is(&s.kind, name))
    }

    /// 是不是 LUMIN：有自己的 UDP 指令，見 [`crate::remote`]
    pub fn lumin(&self) -> bool {
        [&self.maker, &self.model, &self.name].iter().any(|s| {
            let s = s.to_lowercase();
            s.contains("lumin") || s.contains("pixel magic")
        })
    }
}

/// 截短，拿掉控制字元與看不見的排版字元（會把後面的字倒過來寫的那種）
pub fn tidy(s: &str) -> String {
    let odd = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    s.chars().filter(|c| !odd(*c)).take(NAME).collect::<String>().trim().to_owned()
}

/// `urn:av-openhome-org:service:<name>:<版本>`
fn is(kind: &str, name: &str) -> bool {
    let mut p = kind.split(':');
    p.next() == Some("urn")
        && p.next().is_some_and(|d| d.starts_with("av-openhome-org") || d.starts_with("av.openhome.org"))
        && p.next() == Some("service")
        && p.next() == Some(name)
}

fn devices<'a>(d: &'a Node, out: &mut Vec<&'a Node>) {
    out.push(d);
    for k in d.children("deviceList").flat_map(|l| l.children("device")) {
        devices(k, out);
    }
}

fn services(d: &Node, location: &Url, base: &Url) -> Vec<Service> {
    let list = d.children("serviceList").flat_map(|l| l.children("service"));
    list.filter_map(|s| {
        let mut control = base.join(s.get("controlURL")).filter(|_| !s.get("controlURL").is_empty())?;
        // 只和給描述檔的那一台說話：描述檔裡可能寫著換過的舊位址
        control.host = location.host.clone();
        Some(Service { kind: s.get("serviceType").to_owned(), control })
    })
    .collect()
}
