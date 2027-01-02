//! 一個人的名字換了寫法：認錯編碼的標籤重讀之後（`sync::rename`），或拆人名的規則改了（`library::follow`）。
//! 使用者放在他身上的全部跟著走：更正、合併、拆開、分開、標籤、復原紀錄、清單的條件，以及填在別首歌裡的這個名字。
use crate::edit::{self, Edits};
use crate::ext::local::song_key;
use crate::library::Result;
use crate::names::{self, Credit};
use crate::{index, playlist};
use rusqlite::{params, params_from_iter, Connection};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub(crate) struct Renamed {
    /// 原本的鍵
    pub old: String,
    /// 現在的名字
    pub name: String,
    /// 只是名字被切壞，一定是同一個人。不然他本來就有別的歌時，維持他自己的更正：那些歌不能跟著改名、併走
    pub sure: bool,
    /// 原本的名字裡寫著的每一個人：「渋谷凛(CV:福原綾香) from Triad Primus」的福原綾香（渋谷凛）與 Triad Primus
    pub all: Vec<Credit>,
}

impl Renamed {
    /// 原本的名字裡還連著誰。沒有的話，整個名字都是他。
    pub(crate) fn others(&self) -> Vec<String> {
        self.all.iter().flat_map(|c| [Some(&c.name), c.character.as_ref()]).flatten().filter(|x| **x != self.name).map(|x| names::key(x)).collect()
    }
}

/// 內容裡有人名的更正。
const TYPED: &str = "(kind<>'person' AND (field IN ('artist','composer','lyricist','arranger') OR field LIKE 'who:%') OR kind='person' AND field IN ('split','merge'))";
/// 併到誰身上。
const TARGET: &str = "CASE WHEN json_valid(value) THEN value->>'$.key' END";

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn run(db: &Connection, sql: &str, p: &[&str]) -> Result<usize> {
    db.prepare_cached(sql).and_then(|mut q| q.execute(params_from_iter(p))).map_err(err)
}

fn is(db: &Connection, sql: &str, p: &[&str]) -> Result<bool> {
    db.prepare_cached(sql).and_then(|mut q| q.query_row(params_from_iter(p), |r| r.get(0))).map_err(err)
}

fn texts(db: &Connection, sql: &str, p: &[&str]) -> Result<Vec<String>> {
    let mut q = db.prepare_cached(sql).map_err(err)?;
    let rows = q.query_map(params_from_iter(p), |r| r.get::<_, Option<String>>(0)).map_err(err)?;
    rows.filter_map(rusqlite::Result::transpose).collect::<rusqlite::Result<_>>().map_err(err)
}

/// 使用者放過東西的人，以及自己填過的名字。
pub(crate) fn known(db: &Connection) -> Result<HashSet<String>> {
    fn add(v: &Value, out: &mut HashSet<String>) {
        match v {
            Value::String(s) => drop(out.insert(names::key(s))),
            Value::Array(l) => l.iter().for_each(|x| add(x, out)),
            Value::Object(m) => m.values().for_each(|x| add(x, out)),
            _ => {}
        }
    }
    let mut out: HashSet<String> = texts(db, &format!("SELECT key FROM lb_edit WHERE kind='person' UNION SELECT {TARGET} FROM lb_edit WHERE kind='person' AND field='merge' UNION SELECT substr(field,5) FROM lb_edit WHERE field LIKE 'who:%'
        UNION SELECT key FROM lb_undo WHERE kind='person' UNION SELECT key FROM pl_tagged WHERE kind='person' UNION SELECT key FROM lb_mute_who"), &[])?.into_iter().collect();
    for v in texts(db, &format!("SELECT value FROM lb_edit WHERE {TYPED} UNION ALL SELECT old FROM lb_undo WHERE {TYPED} UNION ALL SELECT new FROM lb_undo WHERE {TYPED}"), &[])? {
        serde_json::from_str(&v).iter().for_each(|v| add(v, &mut out));
    }
    for rule in texts(db, "SELECT rule FROM pl_list", &[])? {
        let Ok(rule) = serde_json::from_str::<Value>(&rule) else { continue };
        for v in rule["rules"].as_array().into_iter().flatten().filter(|c| c["f"] == "person").filter_map(|c| c["v"].as_str()) {
            out.extend([v.to_string(), names::key(v)]);
        }
    }
    Ok(out)
}

/// `a` 直接或輾轉併到 `b` 身上。
fn joined(db: &Connection, a: &str, b: &str) -> Result<bool> {
    is(db, &format!("WITH RECURSIVE c(k) AS (SELECT ?1 UNION SELECT {TARGET} FROM c JOIN lb_edit ON kind='person' AND key=c.k AND field='merge') SELECT EXISTS(SELECT 1 FROM c WHERE k=?2)"), &[a, b])
}

/// 放在壞名字上的更正，說的是名字裡的別人，或只是把它寫好看（「絢瀬絵里 (南條愛乃)」）：現在本來就拆對了，不能套到他身上。
fn about(db: &Connection, old: &str, others: &[String]) -> Result<bool> {
    let said = if others.is_empty() { Vec::new() } else { texts(db, "SELECT value FROM lb_edit WHERE kind='person' AND key=?1 UNION ALL SELECT value FROM lb_edit WHERE kind<>'person' AND field='who:'||?1", &[old])? };
    Ok(said.iter().map(|v| names::key(v)).any(|v| others.iter().any(|o| v.contains(o))))
}

/// 把這些人換過去，回傳真的換過去的。`left` 是還有沒有別的歌寫著原本的名字（在不在的磁碟上）：有的話多抄一份，原本的留著。
pub(crate) fn follow<'a>(db: &Connection, known: &HashSet<String>, list: &'a [Renamed], left: &dyn Fn(&str) -> Result<bool>) -> Result<Vec<&'a Renamed>> {
    let new: Vec<String> = list.iter().map(|x| names::key(&x.name)).collect();
    // 換之前就有自己的歌。剛重讀過的（都記在 `lb_todo`）不算；連著別人的壞名字，本人的歌也可能記在另一個錯的名字上
    let songs = "SELECT EXISTS(SELECT 1 FROM people p JOIN credits c ON c.person_id=p.id OR c.char_id=p.id WHERE p.key=?";
    let mut own = Vec::new();
    for (x, k) in list.iter().zip(&new) {
        let mut yes = is(db, &format!("{songs} AND NOT EXISTS(SELECT 1 FROM lb_todo d WHERE d.kind='file' AND d.id=c.track_id))"), &[k])?;
        if !x.others().is_empty() {
            for (y, _) in list.iter().zip(&new).filter(|y| y.1 == k && y.0.old != x.old) {
                yes |= is(db, &format!("{songs})"), &[&y.old])?;
            }
        }
        own.push(yes);
    }
    let (mut to, mut done): (HashMap<&str, &Renamed>, Vec<&Renamed>) = Default::default();
    for ((x, new), own) in list.iter().zip(&new).zip(own) {
        let (old, name) = (x.old.as_str(), x.name.as_str());
        let (left, mine, others) = (left(old)?, known.contains(old), x.others());
        let about = mine && about(db, old, &others)?;
        if mine {
            let go = |table: &str, cols: &str, col: &str, cond: &str, new: &str, old: &str| -> Result<()> {
                let put: Vec<&str> = cols.split(',').map(|c| if c == col { "?1" } else { c }).collect();
                run(db, &format!("INSERT OR IGNORE INTO {table}({cols}) SELECT {} FROM {table} WHERE {cond} AND {col}=?2", put.join(",")), &[new, old])?;
                if !left {
                    run(db, &format!("DELETE FROM {table} WHERE {cond} AND {col}=?"), &[old])?;
                }
                Ok(())
            };
            // 前一批已經抄過的，也換過去
            let copied = "SELECT NOT EXISTS(SELECT 1 FROM lb_edit o WHERE o.kind='person' AND o.key=?1 AND NOT EXISTS(SELECT 1 FROM lb_edit n WHERE n.kind='person' AND n.key=?2 AND n.field=o.field AND n.value=o.value AND n.at=o.at))";
            let whole = !about && (x.sure || !own || is(db, copied, &[old, new])?);
            if others.is_empty() || !about && !own {
                go("lb_edit", "kind,key,field,value,at", "field", "kind<>'person'", &format!("who:{new}"), &format!("who:{old}"))?;
            }
            // 使用者自己已經併成同一個人的：本來就跟得到，標籤當時也貼過去了。再搬會併到自己身上，或繞成一圈
            if joined(db, old, new)? || joined(db, new, old)? {
                to.insert(old, x);
                continue;
            }
            let away = !whole && is(db, "SELECT EXISTS(SELECT 1 FROM lb_edit WHERE kind='person' AND key=? AND field IN ('merge','split'))", &[old])?;
            if away && !others.is_empty() {
                // 已經說過是誰的，標籤當時就貼過去了
                continue;
            }
            // 兩邊都改過同一項的（退回舊版用過一陣子），留比較晚的
            if whole && texts(db, "DELETE FROM lb_edit WHERE kind='person' AND key=?1 AND at<(SELECT o.at FROM lb_edit o WHERE o.kind='person' AND o.key=?2 AND o.field=lb_edit.field) RETURNING field", &[new, old])?.iter().any(|f| f != "name") {
                playlist::parted(db, new)?;
            }
            // 併到別人身上、拆成好幾個人的，標籤也要貼到那些人身上（見 `playlist::merged`）
            let into = |k: &str| -> Result<Vec<String>> { Ok(edit::parts(db, k)?.into_iter().filter(|p| p != old && p != new).collect()) };
            let (mut from, mut parts) = (old, into(new)?);
            if parts.is_empty() && whole {
                (from, parts) = (new, into(old)?);
            }
            for p in &parts {
                playlist::merged(db, from, p, &texts(db, "SELECT COALESCE((SELECT name FROM people WHERE key=?1),?1)", &[p])?.concat())?;
            }
            // 兩邊有同一個標籤時，只要有一邊是自己貼的，就和誰併過來無關
            run(db, "DELETE FROM pl_via WHERE key=?1 AND tag IN (SELECT k.tag FROM pl_tagged k WHERE k.kind='person' AND k.key=?2 AND NOT EXISTS(SELECT 1 FROM pl_via v WHERE v.tag=k.tag AND v.key=?2))", &[new, old])?;
            run(db, "INSERT OR IGNORE INTO pl_via SELECT o.tag,?1,o.src FROM pl_via o WHERE o.key=?2 AND (NOT EXISTS(SELECT 1 FROM pl_tagged k WHERE k.tag=o.tag AND k.kind='person' AND k.key=?1) OR EXISTS(SELECT 1 FROM pl_via v WHERE v.tag=o.tag AND v.key=?1))", &[new, old])?;
            if !left {
                run(db, "DELETE FROM pl_via WHERE key=?", &[old])?;
            }
            go("pl_tagged", "tag,kind,key,name,at", "key", "kind='person'", new, old)?;
            run(db, "UPDATE pl_tagged SET name=? WHERE kind='person' AND key=?", &[name, new])?;
            // 電台不播這個人
            go("lb_mute_who", "key,at", "key", "1", new, old)?;
            if whole {
                go("lb_edit", "kind,key,field,value,at", "key", "kind='person'", new, old)?;
                go("lb_undo", "kind,key,field,batch,old,new,home", "key", "kind='person'", new, old)?;
            }
            if away {
                // 併進他的人、別處填的名字，照舊跟著他併過去的那一位
                done.push(x);
                continue;
            }
            run(db, &format!("UPDATE lb_edit SET value=json_set(value,'$.key',?1) WHERE kind='person' AND field='merge' AND {TARGET}=?2"), &[new, old])?;
            go("pl_via", "tag,key,src", "src", "1", new, old)?;
        }
        if !left && !own && !about {
            // 開著的頁面與電台記的是編號
            run(db, "UPDATE OR IGNORE people SET key=? WHERE key=?", &[new, old])?;
        }
        if mine && !own {
            // 併走、拆開的人名下沒有歌，重建索引時不會再有他，但「已合併」與「更正」要列得出來、名字要對
            let fixed = texts(db, "SELECT value FROM lb_edit WHERE kind='person' AND key=? AND field='name'", &[new])?;
            let name = fixed.first().and_then(|v| serde_json::from_str::<String>(v).ok()).unwrap_or_else(|| name.into());
            run(db, "INSERT INTO people(key,name,norm) VALUES(?,?,?) ON CONFLICT(key) DO UPDATE SET name=excluded.name,norm=excluded.norm", &[new, &name, &crate::text::norm(&name)])?;
        }
        to.insert(old, x);
        done.push(x);
    }
    if !to.is_empty() {
        respell(db, &to)?;
    }
    Ok(done)
}

/// 填在更正與清單條件裡的這些名字：歌手欄預先填好的就是當時的名字，不換的話那幾首會變成另一個人。
fn respell(db: &Connection, to: &HashMap<&str, &Renamed>) -> Result<()> {
    for (table, col, batch) in [("lb_edit", "value", "0"), ("lb_undo", "old", "batch"), ("lb_undo", "new", "batch")] {
        let mut q = db.prepare(&format!("SELECT kind,key,field,{batch},{col} FROM {table} WHERE {col} IS NOT NULL AND {TYPED}")).map_err(err)?;
        let list: Vec<(String, String, String, i64, String)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
        let mut set = db.prepare(&format!("UPDATE {table} SET {col}=? WHERE kind=? AND key=? AND field=? AND {batch}=?")).map_err(err)?;
        for (kind, key, field, n, was) in list {
            let Some(v) = serde_json::from_str(&was).ok().and_then(|v| swap(&v, to)) else { continue };
            set.execute(params![v.to_string(), kind, key, field, n]).map_err(err)?;
        }
    }
    let lists: Vec<(i64, String)> = db.prepare("SELECT id,rule FROM pl_list WHERE rule IS NOT NULL").map_err(err)?.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
    for (id, rule) in lists {
        let (Ok(mut v), mut hit) = (serde_json::from_str::<Value>(&rule), false) else { continue };
        for c in v.get_mut("rules").and_then(Value::as_array_mut).into_iter().flatten().filter(|c| c["f"] == "person" && (c["op"] == "is" || c["op"] == "not")) {
            // 存的已經是鍵；亂碼的鍵再算一次可能就不同了
            if let Some(x) = c["v"].as_str().and_then(|x| to.get(x).or(to.get(names::key(x).as_str()))) {
                c["v"] = json!(names::key(&x.name));
                hit = true;
            }
        }
        if hit {
            db.execute("UPDATE pl_list SET rule=? WHERE id=?", params![v.to_string(), id]).map_err(err)?;
        }
    }
    Ok(())
}

fn swap(v: &Value, to: &HashMap<&str, &Renamed>) -> Option<Value> {
    let at = |s: &str| to.get(names::key(s).as_str());
    let text = |v: &Value| v.as_str().and_then(at).map(|x| json!(x.name));
    let list = match v {
        Value::Array(l) if l.iter().all(Value::is_object) => edit::credits(v),
        Value::Array(l) => return l.iter().any(|x| text(x).is_some()).then(|| l.iter().map(|x| text(x).unwrap_or_else(|| x.clone())).collect()),
        // 併到誰身上
        Value::Object(m) => return text(&v["name"]).map(|n| m.iter().map(|(k, x)| (k.clone(), if k == "name" { n.clone() } else { x.clone() })).collect()),
        _ => return text(v),
    };
    let (mut out, mut hit): (Vec<Credit>, bool) = (Vec::new(), false);
    for c in list {
        let (who, role) = (at(&c.name), c.character.as_deref().and_then(at));
        hit |= who.is_some() || role.is_some();
        // 名字裡連著別人的，現在是好幾個人；角色也可能連著團名
        let mut now: Vec<Credit> = role.into_iter().flat_map(|x| x.all.iter().filter(|n| n.name != x.name).cloned()).collect();
        let role = role.map(|x| x.name.clone()).or(c.character);
        match who.filter(|x| !x.all.is_empty()) {
            Some(x) => now.extend(x.all.iter().map(|n| Credit { name: n.name.clone(), character: role.clone().filter(|_| n.name == x.name).or(n.character.clone()) })),
            None => now.push(Credit { name: who.map_or(c.name, |x| x.name.clone()), character: role }),
        }
        now.into_iter().for_each(|n| if !out.contains(&n) { out.push(n) });
    }
    // 兩半一起填的，現在是一個人
    for (_, name, rest) in names::JOINED.iter().filter(|x| to.contains_key(names::key(x.0).as_str())) {
        if out.iter().any(|c| c.name == *name) {
            out.retain(|c| names::key(&c.name) != names::key(rest));
        }
    }
    hit.then(|| edit::people(&out))
}

/// 選過的歌詞、調過的歌詞時間用畫面上的歌名與演出者當鍵：這些歌（`cond`）畫面上的人名換了，鍵也要換（見 `upkeep::rekey`）。在重建索引之前做。
pub(crate) fn lyrics(db: &Connection, cond: &str, picked: &dyn Fn(&str) -> bool) -> Result<()> {
    let mut edits = None;
    let mut q = db.prepare(&format!("SELECT t.title,COALESCE(t.artist,''),COALESCE(t.dur,0),f.id,f.path,COALESCE(f.tags,'') FROM tracks t JOIN files f ON f.id=t.id WHERE {cond}")).map_err(err)?;
    let mut rows = q.query([]).map_err(err)?;
    while let Some(r) = rows.next().map_err(err)? {
        let mut each = || -> rusqlite::Result<()> {
            let dur: f64 = r.get(2)?;
            let old = song_key(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?, dur);
            if picked(&old) {
                let edits = match &mut edits { Some(e) => e, none => none.insert(Edits::load(db)?) };
                let (title, artist) = index::shown(r.get(3)?, &r.get::<_, String>(4)?, &r.get::<_, String>(5)?, edits);
                let new = song_key(&title, &artist, dur);
                if new != old {
                    db.prepare_cached("INSERT INTO lb_rekey VALUES(?,?)")?.execute([old, new])?;
                }
            }
            Ok(())
        };
        each().map_err(err)?;
    }
    Ok(())
}
