//! 叫一個動作、讀回答。

use crate::device::Service;
use crate::http;
use crate::xml::{self, Node};
use crate::{Error, Result};
use std::time::Duration;

/// 回答最多多大。200 首的 ReadList 約 300 KB
const BIG: usize = 8 * 1024 * 1024;

/// 動作的回答：每個參數一個元素
#[derive(Debug, Clone, PartialEq)]
pub struct Answer(Node);

impl Answer {
    pub fn text(&self, name: &str) -> Result<&str> {
        self.0.child(name).map(|n| n.text.trim()).ok_or(Error::Bad("少了參數"))
    }

    pub fn num(&self, name: &str) -> Result<u32> {
        let t = self.text(name)?;
        // 有的把「沒有」寫成 -1 或留空
        if t.is_empty() || t.starts_with('-') {
            return Ok(0);
        }
        t.split('.').next().unwrap_or_default().parse().map_err(|_| Error::Bad("不是數字"))
    }

    /// 規格是 `1`、`0`，也允許 `true`、`yes`
    pub fn flag(&self, name: &str) -> Result<bool> {
        Ok(matches!(self.text(name)?.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    }
}

/// 要送出去的整份內容。參數照服務定義的順序給
pub fn envelope(kind: &str, action: &str, args: &[(&str, &str)]) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>",
    );
    s.push_str(&format!("<u:{action} xmlns:u=\"{}\">", xml::escape(kind)));
    for (k, v) in args {
        s.push_str(&format!("<{k}>{}</{k}>", xml::escape(v)));
    }
    s.push_str(&format!("</u:{action}></s:Body></s:Envelope>"));
    s
}

/// 叫一個動作。不重試：逾時的時候播放機可能已經做了，要不要再來一次由呼叫的人決定
pub async fn call(to: &Service, action: &str, args: &[(&str, &str)], wait: Duration) -> Result<Answer> {
    let body = envelope(&to.kind, action, args);
    let soap = format!("\"{}#{action}\"", to.kind.replace(['"', '\r', '\n'], ""));
    let headers = [("Content-Type", "text/xml; charset=\"utf-8\""), ("SOAPACTION", soap.as_str())];
    let r = http::ask("POST", &to.control, &headers, body.as_bytes(), wait, BIG).await?;
    read(r.status, &r.body, action)
}

/// 讀回答。錯誤照規格是 500，有的播放機寫 200，所以先看內容
pub fn read(status: u16, body: &[u8], action: &str) -> Result<Answer> {
    let bad = |e| if status == 200 { e } else { Error::Http(status) };
    let root = xml::parse(body).map_err(bad)?;
    if let Some(f) = root.find("Fault") {
        let Some(e) = f.find("UPnPError") else { return Err(Error::Http(status)) };
        let code = e.get("errorCode").parse().map_err(|_| Error::Http(status))?;
        return Err(Error::Upnp { code, text: e.get("errorDescription").to_owned() });
    }
    if status != 200 {
        return Err(Error::Http(status));
    }
    let want = format!("{action}Response");
    root.child("Body").and_then(|b| b.child(&want)).cloned().map(Answer).ok_or(Error::Bad("沒有回答"))
}
