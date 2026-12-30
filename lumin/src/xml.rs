//! 小小的 XML 樹。播放機的回答都很小，讀成一棵樹最好用。
//!
//! 不看命名空間的前綴（`u:`、`s:`、`dc:`），只比後面的名字：各家寫的前綴都不同。
//! 不讀 DOCTYPE、不展開自訂的實體，所以不會去開別的檔案或網址。

use crate::{Error, Result};
use quick_xml::events::{BytesStart, Event};
use quick_xml::XmlVersion;

/// 最多幾層、幾個元素。裝置描述大約 6 層、100 個
const DEPTH: usize = 64;
const NODES: usize = 200_000;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Node {
    /// 沒有前綴的名字
    pub name: String,
    pub attrs: Vec<(String, String)>,
    /// 直接寫在這個元素裡的文字，前後的空白還在
    pub text: String,
    pub kids: Vec<Node>,
}

impl Node {
    /// 直接在下面的第一個
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.kids.iter().find(|k| k.name == name)
    }

    /// 直接在下面的全部
    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.kids.iter().filter(move |k| k.name == name)
    }

    /// 不管多深的第一個，連自己
    pub fn find(&self, name: &str) -> Option<&Node> {
        if self.name == name {
            return Some(self);
        }
        self.kids.iter().find_map(|k| k.find(name))
    }

    /// 下一層那個元素的文字，去掉前後空白；沒有就是空的
    pub fn get(&self, name: &str) -> &str {
        self.child(name).map_or("", |k| k.text.trim())
    }

    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// 整份讀成一棵樹。不是 UTF-8 的字換成 �
pub fn parse(bytes: &[u8]) -> Result<Node> {
    let text = String::from_utf8_lossy(bytes);
    parse_str(text.trim_start_matches('\u{feff}').trim_matches(|c: char| c.is_whitespace() || c == '\0'))
}

pub fn parse_str(text: &str) -> Result<Node> {
    let mut r = quick_xml::Reader::from_str(text);
    // 有的播放機把別人的「&」原樣放進歌名
    r.config_mut().allow_dangling_amp = true;
    let mut open: Vec<Node> = vec![Node::default()];
    let mut count = 0;
    loop {
        match r.read_event().map_err(|_| Error::Bad("XML"))? {
            Event::Start(e) => {
                count += 1;
                if open.len() > DEPTH || count > NODES {
                    return Err(Error::TooBig);
                }
                open.push(node(&e));
            }
            Event::Empty(e) => {
                count += 1;
                if count > NODES {
                    return Err(Error::TooBig);
                }
                let n = node(&e);
                if open.len() == 1 {
                    return Ok(n);
                }
                last(&mut open).kids.push(n);
            }
            // 開頭沒有對上的結尾，quick-xml 會先報錯
            Event::End(_) if open.len() > 1 => {
                let n = open.pop().unwrap_or_default();
                // 最外面的結束就好了，後面接著什麼都不管
                if open.len() == 1 {
                    return Ok(n);
                }
                last(&mut open).kids.push(n);
            }
            Event::Text(t) => last(&mut open).text.push_str(&t.xml10_content()),
            Event::CData(t) => last(&mut open).text.push_str(&t.xml10_content()),
            Event::GeneralRef(e) => {
                let to = &mut last(&mut open).text;
                match e.resolve_char_ref() {
                    Ok(Some(c)) => to.push(c),
                    _ => match quick_xml::escape::resolve_xml_entity(&e) {
                        Some(s) => to.push_str(s),
                        // 自己定義的實體：照寫的留著，不展開
                        None => {
                            to.push('&');
                            to.push_str(&e);
                            to.push(';');
                        }
                    },
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Err(Error::Bad("XML 沒有寫完"))
}

fn last(open: &mut [Node]) -> &mut Node {
    open.last_mut().expect("最外面那一個一直都在")
}

fn node(e: &BytesStart) -> Node {
    let mut all = e.attributes();
    let attrs = all.with_checks(false).flatten().map(|a| {
        let v = a.normalized_value(XmlVersion::Implicit1_0).map(|v| v.into_owned());
        (a.key.local_name().as_ref().to_owned(), v.unwrap_or_else(|_| a.value.to_string()))
    });
    Node { name: e.local_name().as_ref().to_owned(), attrs: attrs.collect(), ..Node::default() }
}

/// 放進 XML 裡的文字。XML 1.0 不能有的字元拿掉，不然整份會被當成壞的
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(' '),
            c if c < ' ' || c == '\u{fffe}' || c == '\u{ffff}' => {}
            c => out.push(c),
        }
    }
    out
}
