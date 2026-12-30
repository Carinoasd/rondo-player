//! 背景的批次查詢：一次要求處理很多張專輯或很多個人，比對的規則和逐筆查詢完全相同。
//!
//! 專輯先把品番併在一起搜尋；候選的演出者在音樂庫裡還有好幾張沒查，就一次拿回這個人的全部發行來比對。
//! 剩下的把名稱併在一起搜尋。人物有編號的一次查六十個，只有名字的一次查十個。
use super::judge::{self, Album, Person, Verdict};
use super::net::Fail;
use super::{fetch, local, Ext, MUSICBRAINZ};
use crate::library::{now, Result};
use crate::names;
use rusqlite::params;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::Duration;

type Got<T> = std::result::Result<T, Fail>;

/// 掛在「群星」名下的發行有幾十萬張，不能整批拿。
const VARIOUS: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
/// 同一位演出者還有這麼多張沒查才整批拿；發行太多的人也不拿。
const WORTH: usize = 3;
const TOO_MANY: u64 = 600;

/// 一張專輯目前的進度。
struct Job {
    album: Album,
    good: Vec<(Verdict, Value)>,
    /// 沾得上邊的候選，留給使用者選
    seen: Vec<Value>,
    done: bool,
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

impl Ext {
    /// 對方忙線時留在原地等，已經查到的才不會白費；每次送出前先做正在看的。
    fn patient<T>(&self, f: impl Fn() -> Got<T>) -> Got<T> {
        loop {
            self.urgent(MUSICBRAINZ);
            if self.quit.load(Ordering::SeqCst) || self.busy.any() {
                return Err(Fail::Stopped);
            }
            match f() {
                Err(Fail::Hold(d)) if d <= Duration::from_secs(30) => {}
                r => return r,
            }
        }
    }

    pub(super) fn albums(&self, keys: &[String], at: u64) -> Got<()> {
        let mut jobs = Vec::new();
        for k in keys.iter().filter(|k| !self.fresh("album", k)) {
            let Some(a) = self.read(|db| local::album(db, k))? else { continue };
            if a.mbid.is_some() || self.store.get("album", k).is_some_and(|x| x.by == "user" || x.state == "ok") {
                self.patient(|| self.album(k, at))?;
            } else {
                jobs.push(Job { album: a, good: Vec::new(), seen: Vec::new(), done: false });
            }
        }
        for (by, most) in [(fetch::By::Catalog, 20), (fetch::By::Title, 8)] {
            let list = jobs.iter().enumerate().filter(|j| !j.1.done && !self.fresh("album", &j.1.album.key)).filter_map(|(i, j)| Some((i, by.query(&j.album)?))).collect();
            for (part, q) in fetch::pack(list, most) {
                let (all, whole) = self.patient(|| fetch::many_releases(&self.net, &q))?;
                for i in part {
                    let j = &mut jobs[i];
                    if self.fresh("album", &j.album.key) {
                        j.done = true; // 剛才和同一位演出者的其他專輯一起查到了
                        continue;
                    }
                    let known: HashSet<String> = j.seen.iter().map(|r| text(r, "id").to_string()).collect();
                    let new: Vec<Value> = all.iter().filter(|r| judge::near(&j.album, r) && !known.contains(text(r, "id"))).cloned().collect();
                    let hits = fetch::worthy(&j.album, &new);
                    j.seen.extend(new);
                    if hits.is_empty() && !whole && by == fetch::By::Title {
                        // 結果太多，這一張可能被擠掉了：單獨查
                        let k = j.album.key.clone();
                        self.patient(|| self.album(&k, at))?;
                        j.done = true;
                        continue;
                    }
                    self.verify(j, hits, at)?;
                    if !j.done && j.good.iter().any(|g| g.0.edition) {
                        self.finish(j, at)?;
                    }
                }
            }
        }
        for j in jobs.iter_mut().filter(|j| !j.done) {
            if j.good.is_empty() && !self.fresh("album", &j.album.key) {
                let known: HashSet<String> = j.seen.iter().map(|r| text(r, "id").to_string()).collect();
                let hits: Vec<Value> = fetch::last_try(&j.album, |url| self.patient(|| self.net.json(url)))?.into_iter().filter(|r| !known.contains(text(r, "id"))).collect();
                j.seen.extend(hits.iter().cloned());
                self.verify(j, hits, at)?;
            }
            if j.done {
                continue;
            }
            self.finish(j, at)?;
        }
        Ok(())
    }

    fn finish(&self, j: &mut Job, at: u64) -> Got<()> {
        j.done = true;
        if self.fresh("album", &j.album.key) {
            return Ok(());
        }
        match fetch::choose(std::mem::take(&mut j.good)) {
            Some((r, edition)) => self.save_album(&j.album, &r, edition, "auto", at).map(drop),
            None => {
                j.seen.truncate(12);
                self.no_album(&j.album.key, fetch::release_options(&j.seen), at)
            }
        }
    }

    /// 候選要拿完整內容來比對才算數。
    fn verify(&self, j: &mut Job, hits: Vec<Value>, at: u64) -> Got<()> {
        for r in hits {
            for (id, who) in self.artists_to_sweep(&j.album, &r)? {
                self.sweep(&id, &who, at)?;
                if self.fresh("album", &j.album.key) {
                    j.done = true;
                    return Ok(());
                }
            }
            // 整批拿的時候已經比過這一張
            if judge::list(&r, "artist-credit").any(|c| super::lock(&self.swept).get(text(&c["artist"], "id")).is_some_and(|x| x.contains(&j.album.key))) {
                continue;
            }
            let Some(full) = fetch::none_if_missing(self.patient(|| fetch::release(&self.net, text(&r, "id"))))? else { continue };
            let v = judge::album(&j.album, &full);
            if v.ok {
                let edition = v.edition;
                j.good.push((v, full));
                if edition {
                    break;
                }
            }
        }
        Ok(())
    }

    /// 還沒查的專輯，演出者是這個人。
    fn waiting(&self, who: &str) -> Got<Vec<String>> {
        self.read(|db| -> Result<Vec<String>> {
            let mut q = db.prepare_cached("SELECT DISTINCT a.key FROM people p JOIN album_artists aa ON aa.person_id=p.id JOIN albums a ON a.id=aa.album_id
                LEFT JOIN x_item x ON x.kind='album' AND x.key=a.key WHERE p.key=?1 AND a.n>0 AND (x.key IS NULL OR (x.due<?2 AND x.by IS NOT 'user'))").map_err(|e| e.to_string())?;
            let r = q.query_map(params![who, now()], |r| r.get(0)).map_err(|e| e.to_string())?.collect::<rusqlite::Result<_>>();
            r.map_err(|e| e.to_string())
        })
    }

    fn artists_to_sweep(&self, a: &Album, r: &Value) -> Got<Vec<(String, String)>> {
        let mut out = Vec::new();
        for c in judge::list(r, "artist-credit") {
            let id = text(&c["artist"], "id");
            if !local::is_mbid(id) || id == VARIOUS || super::lock(&self.swept).contains_key(id) {
                continue;
            }
            for who in HashSet::from([names::key(text(c, "name")), names::key(text(&c["artist"], "name"))]) {
                if a.names.contains(&who) && self.waiting(&who)?.len() >= WORTH {
                    out.push((id.to_string(), who));
                    break;
                }
            }
        }
        Ok(out)
    }

    /// 拿回一位演出者的全部發行，和這個人還沒查的每張專輯比對。
    fn sweep(&self, id: &str, who: &str, at: u64) -> Got<()> {
        let mut mine = Vec::new();
        for k in self.waiting(who)? {
            if let Some(a) = self.read(|db| local::album(db, &k))?.filter(|a| a.mbid.is_none()) {
                mine.push((a, Vec::new()));
            }
        }
        let mut offset = 0;
        loop {
            let page = match self.patient(|| fetch::releases_of(&self.net, id, offset)) {
                // 這個編號沒有資料，或回應不能用：改成逐張查
                Err(Fail::Missing | Fail::Bad(_)) => {
                    super::lock(&self.swept).insert(id.into(), HashSet::new());
                    return Ok(());
                }
                r => r?,
            };
            let total = page["release-count"].as_u64().unwrap_or(0);
            if total > TOO_MANY {
                super::lock(&self.swept).insert(id.into(), HashSet::new());
                return Ok(());
            }
            let mut n = 0;
            for r in judge::list(&page, "releases") {
                n += 1;
                for (a, good) in &mut mine {
                    if judge::worth(a, r) > 0.0 {
                        let v = judge::album(a, r);
                        if v.ok {
                            good.push((v, r.clone()));
                        }
                    }
                }
            }
            offset += n;
            if n == 0 || offset as u64 >= total {
                break;
            }
        }
        super::lock(&self.swept).insert(id.into(), mine.iter().map(|m| m.0.key.clone()).collect());
        for (a, good) in mine {
            // 沒對上的不下定論，之後照名稱再找一次
            if let Some((r, edition)) = fetch::choose(good) {
                self.save_album(&a, &r, edition, "auto", at)?;
            }
        }
        Ok(())
    }

    pub(super) fn people(&self, keys: &[String], at: u64) -> Got<()> {
        let (mut known, mut named): (Vec<(Person, String, &str)>, Vec<Person>) = Default::default();
        for k in keys.iter().filter(|k| !self.fresh("person", k)) {
            let Some(p) = self.read(|db| local::person(db, k))? else { continue };
            if self.store.get("person", k).is_some_and(|x| x.by == "user") {
                self.patient(|| self.person(k, at))?;
            } else if let Some((id, by)) = p.mbid.clone().map(|x| (x, "tag")).or_else(|| self.store.hint(k).map(|x| (x, "release"))) {
                known.push((p, id, by));
            } else {
                named.push(p);
            }
        }
        for part in known.chunks(60) {
            let ids: Vec<String> = part.iter().map(|x| x.1.clone()).collect::<HashSet<_>>().into_iter().collect();
            let got: HashMap<String, Value> = self.patient(|| fetch::artists_by_id(&self.net, &ids))?.into_iter().map(|a| (text(&a, "id").to_string(), a)).collect();
            for (p, id, by) in part {
                match got.get(id) {
                    Some(a) if *by != "tag" || self.read(|db| local::is_mine(db, p, a))? => drop(self.save_person(&p.key, a, by, true, at)?),
                    // 編號併到別人名下時搜尋不到，單獨查會轉過去；不是這個人的，單獨查會改用名字找
                    _ => self.patient(|| self.person(&p.key, at))?,
                }
            }
        }
        let list = named.iter().enumerate().map(|(i, p)| (i, fetch::name_query(p))).collect();
        for (part, q) in fetch::pack(list, 10) {
            let (all, whole) = self.patient(|| fetch::artists_by_name(&self.net, &q))?;
            for p in part.into_iter().map(|i| &named[i]) {
                let mine: Vec<Value> = all.iter().filter(|a| judge::same_name(p, a)).cloned().collect();
                if mine.is_empty() && !whole {
                    self.patient(|| self.person(&p.key, at))?;
                    continue;
                }
                match fetch::prove(p, &mine, |url| self.patient(|| self.net.json(url)))? {
                    fetch::Found::Yes(a, _) => drop(self.save_person(&p.key, &a, "auto", false, at)?),
                    fetch::Found::No(o) => self.no_person(&p.key, o, at)?,
                }
            }
        }
        Ok(())
    }
}
