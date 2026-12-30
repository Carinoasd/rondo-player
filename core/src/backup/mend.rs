//! 損壞的資料庫自動修復：以最近一份好的備份為底，再把損壞的檔案裡還讀得到的全部補回去。
//!
//! 音樂庫修好後放在 `restore/pending.db`，由 `apply` 換上，斷電也不會兩頭落空。損壞的檔案改名留著，從不刪除。
use super::*;
use std::collections::VecDeque;

/// 執行中發現損壞時留下的記號，下次啟動才修。
fn mark(data: &Path) -> PathBuf {
    data.join("restore").join("mend")
}

/// 兩個資料庫有沒有哪個壞了；壞了就留下記號。要讀完整個檔案，只在背景或啟動失敗時用。
pub fn look(data: &Path) -> bool {
    let bad = |p: &Path| matches!(health(p), Ok(Health::Bad));
    let bad = bad(&live(data)) || bad(&path_for(&live(data)));
    if bad {
        if let Err(e) = fs::create_dir_all(data.join("restore")).and_then(|_| fs::write(mark(data), "")) {
            crate::log(&format!("無法留下修復的記號：{e}"));
        }
    }
    bad
}

/// 啟動時、開啟資料庫之前呼叫。沒有記號就立刻返回；修不好時資料維持原樣。
pub fn run(data: &Path) -> Result<()> {
    if waiting(&live(data)).exists() {
        let _one = lock(&ONE);
        external(&live(data))?;
    }
    if !mark(data).exists() {
        return Ok(());
    }
    let _ = fs::remove_file(mark(data));
    let _one = lock(&ONE);
    let live = live(data);
    if matches!(health(&path_for(&live))?, Health::Bad) {
        external(&live)?;
    }
    let pending = data.join("restore").join("pending.db");
    // 已經有要還原的備份時，由它換上
    if pending.exists() || !matches!(health(&live)?, Health::Bad) {
        return Ok(());
    }
    crate::log("音樂庫的資料庫已損壞，正在修復");
    let tmp = library(data, &live)?;
    settle(&tmp.0, &pending)
}

/// 最近一份通過檢查的備份，解開後的檔案。磁碟寫不進去不代表備份是壞的，要回報錯誤，不能當成沒有備份。
fn newest(data: &Path) -> Result<Option<Tmp>> {
    // 每日備份都沒有了，才用升級前的
    for b in list(data).into_iter().chain(upgrades(data)) {
        match checked(data, &b.path) {
            Ok((tmp, _)) => {
                crate::log(&format!("以這份備份為底：{}", b.path.display()));
                return Ok(Some(tmp));
            }
            Err(e) if e.starts_with(WRITE) => return Err(e),
            Err(e) => crate::log(&format!("這份備份不能用：{}：{e}", b.path.display())),
        }
    }
    Ok(None)
}

fn library(data: &Path, live: &Path) -> Result<Tmp> {
    let dir = data.join("restore");
    fs::create_dir_all(&dir).map_err(err)?;
    // 上次修到一半被關掉的留下一大份；現在還在啟動，不會有別人在用
    for f in fs::read_dir(&dir).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with("rondo-")) {
        let _ = fs::remove_file(f.path());
    }
    let base = newest(data)?;
    let any = base.is_some();
    let mut from = whole(live);
    // 損壞的剛好是目錄時，其他頁都還在，只是不知道哪張表從哪裡開始；備份是逐頁複製的，借它的目錄來讀
    let mut borrowed = None;
    if let (Err(e), Some(b)) = (&from, &base) {
        crate::log(&format!("損壞的檔案沒有目錄：{e}"));
        match graft(live, &b.0, &dir).and_then(|t| whole(&t.0).map(|w| (t, w)).map_err(err)) {
            Ok((t, w)) => (borrowed, from) = (Some(t), Ok(w)),
            Err(e) => crate::log(&format!("借用備份的目錄也讀不到：{e}")),
        }
    }
    let tmp = base.unwrap_or_else(|| Tmp::new(&dir));
    let db = lib::open(&tmp.0)?;
    db.execute_batch("PRAGMA synchronous=OFF").map_err(err)?;
    let tx = db.unchecked_transaction().map_err(err)?;
    if any {
        // 外部資料另外有檔案，不從備份換；撤銷過的手機不能因為修復而復活，只認損壞的檔案裡讀得到的
        for n in bk(&tx).map_err(err)? {
            tx.execute_batch(&format!("DROP TABLE {}", q(&n))).map_err(err)?;
        }
        for n in secrets(&tx).map_err(err)?.into_iter().chain(PHONE.map(String::from)) {
            if has(&tx, &n).map_err(err)? {
                tx.execute_batch(&format!("DELETE FROM {}", q(&n))).map_err(err)?;
            }
        }
        for k in [REMOTE, "ph_salt"] {
            set_raw(&tx, k, None).map_err(err)?;
        }
    }
    let most = highest(&tx);
    let got = match from {
        Ok((from, tables)) => {
            if from.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).is_ok_and(|v| v > lib::VERSION) {
                return Err(NEWER.into());
            }
            for (name, sql) in tables.iter().filter(|t| borrowed.is_none() || !t.0.starts_with("bk_")) {
                merge(&from, &tx, name, name, sql, borrowed.is_some())?;
            }
            // 自動編號接著用過的，刪掉的清單的編號不能給新的
            let used = from.prepare("SELECT name,seq FROM sqlite_sequence").and_then(|mut q| q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<(String, i64)>>>()).unwrap_or_default();
            for (name, seq) in used {
                tx.execute("UPDATE sqlite_sequence SET seq=MAX(seq,?2) WHERE name=?1", (&name, seq)).map_err(err)?;
                tx.execute("INSERT INTO sqlite_sequence(name,seq) SELECT ?1,?2 WHERE NOT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name=?1) AND EXISTS(SELECT 1 FROM sqlite_master WHERE name=?1 AND sql LIKE '%AUTOINCREMENT%')", (&name, seq)).map_err(err)?;
            }
            true
        }
        Err(_) => false,
    };
    if !any && !got {
        return Err("沒有可用的備份，損壞的資料庫也讀不到".into());
    }
    // 專輯、歌曲、人物由 files 重新推導；編號不能變小
    for (k, v) in [("names", None), (LAST_ID, Some(most.max(highest(&tx)).to_string())), (RESTORED, Some(dumps(&json!(format!("mend-{:.0}", lib::now() * 1e6)))))] {
        set_raw(&tx, k, v.as_deref()).map_err(err)?;
    }
    tx.execute_batch("CREATE TABLE IF NOT EXISTS bk_meta(k TEXT PRIMARY KEY, v TEXT)").map_err(err)?;
    for (k, v) in [("format", FORMAT.to_string()), ("app", env!("CARGO_PKG_VERSION").into()), ("created", (lib::now() as i64).to_string())] {
        tx.execute("INSERT OR REPLACE INTO bk_meta VALUES(?,?)", [k, &v]).map_err(err)?;
    }
    tx.commit().map_err(err)?;
    db.query_row("PRAGMA journal_mode=DELETE", [], |_| Ok(())).map_err(err)?;
    if !sound(&db, "integrity_check").map_err(err)? {
        return Err("修復後的資料沒有通過檢查".into());
    }
    db.close().map_err(|e| err(e.1))?;
    Ok(tmp)
}

/// 損壞的外部資料庫先搬到這裡，全部找回來才改成 `.bad-時間`；還在就代表沒做完，下次啟動接著做。
fn waiting(live: &Path) -> PathBuf {
    with(&path_for(live), ".mend")
}

/// 換掉損壞的外部資料庫。手動配對從備份與損壞的檔案找回來；圖片與線索是快取，會再抓。
/// 搬開之後不論停在哪裡、磁碟滿了，都能重做；找不回來也要能開啟，所以搬開之後的錯誤只記下來。
pub(crate) fn external(live: &Path) -> Result<()> {
    let (path, old) = (path_for(live), waiting(live));
    if !old.exists() {
        shift(&path, &old)?;
    } else if !path.exists() {
        // 上次只搬了一部分：剩下的也搬過去，不能被當成新檔案的一部分
        for p in PARTS.iter().filter(|p| with(&path, p).exists()) {
            fs::rename(with(&path, p), with(&old, p)).map_err(err)?;
        }
    } else if matches!(health(&path), Ok(Health::Bad)) {
        aside(&path)?;
    }
    let fill = || -> Result<PathBuf> {
        let to = Connection::open(&path).map_err(err)?;
        to.busy_timeout(Duration::from_secs(30)).map_err(err)?;
        to.execute_batch(&crate::ext::store::schema("main")).map_err(err)?;
        let tx = to.unchecked_transaction().map_err(err)?;
        // 上次沒做完、之後又選過的，以新的為準
        tx.execute_batch("CREATE TEMP TABLE chosen AS SELECT * FROM main.x_item WHERE by='user'").map_err(err)?;
        if let Some(base) = live.parent().map(newest).transpose()?.flatten() {
            let from = open(&base.0, true, true).map_err(err)?;
            for (name, sql) in tables(&from).map_err(err)? {
                if let Some(to) = name.strip_prefix("bk_").filter(|n| *n != "meta" && !SKIP.contains(n)) {
                    merge(&from, &tx, &name, to, &sql, false)?;
                }
            }
        }
        if let Ok((from, tables)) = whole(&old) {
            for (name, sql) in tables.iter().filter(|t| !SKIP.contains(&t.0.as_str())) {
                merge(&from, &tx, name, name, sql, false)?;
            }
        }
        // 圖片都沒了，查到的資料要再抓一次
        tx.execute_batch("INSERT OR REPLACE INTO main.x_item SELECT * FROM chosen; DROP TABLE chosen; UPDATE x_item SET due=1 WHERE state='ok'").map_err(err)?;
        tx.commit().map_err(err)?;
        // 主檔最後才改名：它還在就會重做
        let to = spare(&path);
        for p in PARTS.iter().rev().filter(|p| with(&old, p).exists()) {
            fs::rename(with(&old, p), with(&to, p)).map_err(err)?;
        }
        Ok(to)
    };
    match fill() {
        Ok(to) => crate::log(&format!("外部資料庫已損壞，原檔留在 {}", to.display())),
        Err(e) => crate::log(&format!("外部資料沒有全部找回來，下次啟動再試：{e}")),
    }
    Ok(())
}

type Source = (Connection, Vec<(String, String)>);

fn whole(path: &Path) -> rusqlite::Result<Source> {
    let db = open(path, true, true)?;
    let t = tables(&db)?;
    Ok((db, t))
}

/// 損壞的檔案的複本，但目錄（`sqlite_master` 的那幾頁）換成備份的。
fn graft(live: &Path, base: &Path, dir: &Path) -> Result<Tmp> {
    use std::io::{Seek, SeekFrom};
    let mut src = File::open(base).map_err(err)?;
    let mut head = [0; 18];
    src.read_exact(&mut head).map_err(err)?;
    let size = match u16::from_be_bytes([head[16], head[17]]) { 1 => 65536, n => n as usize };
    let mut page = |no: u32| -> std::io::Result<Vec<u8>> {
        let mut b = vec![0; size];
        src.seek(SeekFrom::Start(no.saturating_sub(1) as u64 * size as u64))?;
        src.read_exact(&mut b).map(|_| b)
    };
    let pages = |p: &Path| fs::metadata(p).map(|m| m.len().div_ceil(size as u64) as u32).map_err(err);
    // 新的頁接在最後面，原本的都不蓋掉；備份目錄裡寫的位置也都要在檔案裡面
    let mut end = pages(live)?.max(pages(base)?);
    let mut out: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut todo = vec![(1, 1)];
    while let Some((no, to)) = todo.pop() {
        let mut b = page(no).map_err(err)?;
        let at = if no == 1 { 100 } else { 0 };
        let be = |b: &[u8], i: usize| -> usize { u16::from_be_bytes([b[i], b[i + 1]]) as usize };
        match b[at] {
            13 => {}
            5 if out.len() < 1000 => {
                let cells: Vec<usize> = (0..be(&b, at + 3)).map(|i| be(&b, at + 12 + i * 2)).chain([at + 8]).collect();
                for c in cells {
                    let child = b.get(c..c + 4).and_then(|x| x.try_into().ok()).map(u32::from_be_bytes).ok_or(BAD)?;
                    end += 1;
                    b[c..c + 4].copy_from_slice(&end.to_be_bytes());
                    todo.push((child, end));
                }
            }
            _ => return Err(BAD.into()),
        }
        out.push((to, b));
    }
    // 總頁數；沒有空頁
    out[0].1[28..32].copy_from_slice(&end.to_be_bytes());
    out[0].1[32..40].fill(0);
    let tmp = Tmp::new(dir);
    fs::copy(live, &tmp.0).map_err(err)?;
    let mut f = File::options().write(true).open(&tmp.0).map_err(err)?;
    f.set_len(end as u64 * size as u64).map_err(err)?;
    for (to, b) in out {
        f.seek(SeekFrom::Start((to as u64 - 1) * size as u64)).and_then(|_| f.write_all(&b)).map_err(err)?;
    }
    Ok(tmp)
}

fn tables(db: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut q = db.prepare("SELECT name,sql FROM main.sqlite_master WHERE type='table' AND sql LIKE 'CREATE TABLE %' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'")?;
    // 有幾列讀不到，其他的照用
    let r = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.map_while(rusqlite::Result::ok).collect::<Vec<_>>();
    if r.is_empty() { Err(rusqlite::Error::QueryReturnedNoRows) } else { Ok(r) }
}

/// 整張表連同索引都沒有壞。讀到底沒有出錯不代表完整：被截短或變成 0 的頁，讀起來可能只是少了幾列。
fn sound_table(db: &Connection, name: &str) -> bool {
    db.query_row(&format!("PRAGMA main.integrity_check('{}')", name.replace('\'', "''")), [], |r| r.get::<_, String>(0)).is_ok_and(|s| s == "ok")
}

/// 不是真的一列：損壞的頁讀出來是空的或一串 0。`files` 有一列這樣，之後每次掃描都會失敗。
fn junk(table: &str, cols: &[(String, String, i64)], row: &[Sql]) -> bool {
    let torn = |v: &Sql| matches!(v, Sql::Text(s) if s.contains('\0'));
    let id = |c: &(String, String, i64)| c.2 > 0 && c.1.eq_ignore_ascii_case("INTEGER");
    let text = |c: &(String, String, i64)| c.2 > 0 && c.1.eq_ignore_ascii_case("TEXT") || c.0 == "path" && table != "pl_song";
    row.len() > 1 && cols.iter().zip(row).all(|(c, v)| id(c) || *v == Sql::Null)
        || cols.iter().zip(row).any(|(c, v)| text(c) && (torn(v) || !matches!(v, Sql::Text(s) if !s.is_empty())))
        || table == "files" && cols.iter().zip(row).any(|(c, v)| torn(v) || c.0 == "id" && !matches!(v, Sql::Integer(1..=MAX_ID)))
}

/// 把 `name` 讀得到的列放進 `into`。整張都讀得到時以它為準（之後刪掉的也算數）；有缺時和原有的合在一起。
/// `prove`：位置是借來的，要先看到幾列和原有的相同，才相信那裡真的是這張表。
fn merge(from: &Connection, to: &Connection, name: &str, into: &str, sql: &str, prove: bool) -> Result<()> {
    if !has(to, into).map_err(err)? && (name != into || to.execute_batch(sql).is_err()) {
        return Ok(());
    }
    let have = columns(from, "main", name).unwrap_or_default();
    let want = columns(to, "main", into).map_err(err)?;
    let both: Vec<(String, String, i64)> = want.iter().filter(|w| have.iter().any(|h| h.0.eq_ignore_ascii_case(&w.0))).cloned().collect();
    let cols: Vec<String> = both.iter().map(|w| q(&w.0)).collect();
    if cols.is_empty() {
        return Ok(());
    }
    let (n, list, dest) = (cols.len(), cols.join(","), q(into));
    let mut known: HashSet<String> = HashSet::new();
    if prove {
        let mut some = to.prepare(&format!("SELECT {list} FROM {dest} ORDER BY random() LIMIT 200")).map_err(err)?;
        let mut rows = some.query([]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            known.insert(format!("{:?}", (0..n).map(|i| r.get::<_, Sql>(i)).collect::<rusqlite::Result<Vec<_>>>().map_err(err)?));
        }
    }
    let (mut rows, mut same, mut odd) = (0, 0, 0);
    let whole = walk(from, name, &list, n, &mut |row| {
        if junk(into, &both, &row) {
            odd += 1;
            return Ok(());
        }
        rows += 1;
        same += usize::from(prove && known.contains(&format!("{row:?}")));
        Ok(())
    })? && odd == 0 && sound_table(from, name);
    if prove && same == 0 {
        if rows > 0 {
            crate::log(&format!("{name} 無法確認，用備份裡的"));
        }
        return Ok(());
    }
    // 備份裡的只是一部分（使用者選的），不能當成整張表
    if whole && name == into {
        to.execute_batch(&format!("DELETE FROM {dest}")).map_err(err)?;
    } else if !whole {
        crate::log(&format!("{name} 有一部分讀不到，找回 {rows} 列"));
    }
    let keyed = want.iter().any(|c| c.2 > 0) || count(to, &format!("SELECT COUNT(*) FROM pragma_index_list('{}') WHERE \"unique\"=1", into.replace('\'', "''"))) > 0;
    let marks: Vec<String> = (1..=n).map(|i| format!("?{i}")).collect();
    let add = if keyed || whole {
        format!("INSERT OR REPLACE INTO {dest}({list}) VALUES({})", marks.join(","))
    } else {
        let same = cols.iter().zip(&marks).map(|(c, m)| format!("{c} IS {m}")).collect::<Vec<_>>().join(" AND ");
        format!("INSERT INTO {dest}({list}) SELECT {} WHERE NOT EXISTS(SELECT 1 FROM {dest} WHERE {same})", marks.join(","))
    };
    let mut add = to.prepare(&add).map_err(err)?;
    walk(from, name, &list, n, &mut |row| if junk(into, &both, &row) { Ok(()) } else { match add.execute(params_from_iter(row)) {
        // 讀到的內容不合規定，那一列不要
        Err(e) if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) => Ok(()),
        r => r.map(drop).map_err(err),
    } })?;
    Ok(())
}

/// 沒有 rowid 的表：從頭讀到壞掉的地方，再從另一頭讀回來。
fn ends(db: &Connection, name: &str, list: &str, n: usize, each: &mut dyn FnMut(Vec<Sql>) -> Result<()>) -> Result<bool> {
    let mut keys: Vec<_> = columns(db, "main", name).unwrap_or_default().into_iter().filter(|c| c.2 > 0).collect();
    keys.sort_by_key(|c| c.2);
    for tail in [" ASC", " DESC"] {
        let order = keys.iter().map(|k| q(&k.0) + tail).collect::<Vec<_>>().join(",");
        let Ok(mut all) = db.prepare(&format!("SELECT {list} FROM main.{} ORDER BY {order}", q(name))) else { return Ok(false) };
        let Ok(mut rows) = all.query([]) else { continue };
        loop {
            match rows.next() {
                Ok(Some(r)) => match (0..n).map(|i| r.get::<_, Sql>(i)).collect::<rusqlite::Result<Vec<_>>>() {
                    Ok(row) => each(row)?,
                    Err(_) => break,
                },
                Ok(None) => return Ok(tail == " ASC"),
                Err(_) => break,
            }
        }
    }
    Ok(false)
}

/// 最多試幾次。
const TRIES: usize = 4000;

/// 逐列讀一張表，不經過索引。碰到壞掉的地方就從另一頭讀回來，中間的缺口再對半試，直到夾出讀不到的那幾頁。
/// 全部讀到時回傳 true。
fn walk(db: &Connection, name: &str, list: &str, n: usize, each: &mut dyn FnMut(Vec<Sql>) -> Result<()>) -> Result<bool> {
    let from = format!("SELECT rowid,{list} FROM main.{} NOT INDEXED WHERE rowid>?1 AND rowid<?2 ORDER BY rowid", q(name));
    let (Ok(mut up), Ok(mut down)) = (db.prepare(&from), db.prepare(&format!("{from} DESC"))) else { return ends(db, name, list, n, each) };
    let mut read = |up_: bool, lo: i64, hi: i64| -> Result<(Option<i64>, bool)> {
        let mut last = None;
        let Ok(mut rows) = (if up_ { &mut up } else { &mut down }).query([lo, hi]) else { return Ok((None, false)) };
        loop {
            let row = match rows.next() {
                Ok(Some(r)) => (0..=n).map(|i| r.get::<_, Sql>(i)).collect::<rusqlite::Result<Vec<_>>>(),
                Ok(None) => return Ok((last, true)),
                Err(_) => return Ok((last, false)),
            };
            let Ok(mut row) = row else { return Ok((last, false)) };
            if let Sql::Integer(i) = row.remove(0) {
                last = Some(i);
            }
            each(row)?;
        }
    };
    let (lo, done) = read(true, i64::MIN, i64::MAX)?;
    if done {
        return Ok(true);
    }
    let lo = lo.unwrap_or(i64::MIN);
    let mut gaps = VecDeque::from([(lo, read(false, lo, i64::MAX)?.0.unwrap_or(i64::MAX))]);
    for _ in 0..TRIES {
        let Some((lo, hi)) = gaps.pop_front() else { break };
        let mid = ((lo as i128 + hi as i128).div_euclid(2)) as i64;
        if mid <= lo {
            continue;
        }
        let (at, done) = read(true, mid - 1, hi)?;
        let at = at.unwrap_or(mid - 1);
        if !done && at > lo {
            gaps.push_back((at, hi));
        }
        let (at, done) = read(false, lo, mid)?;
        if !done {
            gaps.push_back((lo, at.unwrap_or(mid)));
        }
    }
    Ok(false)
}
