//! 從 Bangumi 官方匯出的整包做出歌曲資料：`cargo run --release -p rondo-core --example songdb -- <dump.zip> <songs.db>`
//! 只給 `<songs.db>` 時從標準輸入考題：一行一首「歌名、演出者、年份、專輯」（用 Tab 分開），印出屬於哪幾部、什麼用途。
use rondo_core::ext::songs::{build, Book};
fn main() {
    let a: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    let t = std::time::Instant::now();
    if let [zip, to] = &a[..] {
        let n = build(zip, to, &|| Ok(())).unwrap();
        println!("{n} 首，{:.1} 秒，{:.1} MB", t.elapsed().as_secs_f64(), std::fs::metadata(to).unwrap().len() as f64 / 1048576.0);
        return;
    }
    let book = Book::read(&a[0]).unwrap();
    for l in std::io::stdin().lines() {
        let l = l.unwrap();
        let mut c = l.split('\t');
        let mut x = || c.next().unwrap_or_default();
        let (title, artist, year, album) = (x(), x(), x(), x());
        println!("{}", serde_json::json!(book.find(title, artist, album, year.parse().ok())));
    }
}
