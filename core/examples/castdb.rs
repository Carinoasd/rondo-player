//! 從 Bangumi 官方匯出的整包做出離線的角色資料：`cargo run --release -p rondo-core --example castdb -- <dump.zip> <cast.db>`
fn main() {
    let a: Vec<std::path::PathBuf> = std::env::args_os().skip(1).map(Into::into).collect();
    let t = std::time::Instant::now();
    let n = rondo_core::ext::offline::build(&a[0], &a[1], &|| false).unwrap();
    println!("{n} 部，{:.1} 秒，{:.1} MB", t.elapsed().as_secs_f64(), std::fs::metadata(&a[1]).unwrap().len() as f64 / 1048576.0);
}
