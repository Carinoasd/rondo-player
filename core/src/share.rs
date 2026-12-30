//! 網路資料夾（`\\主機\分享`、對應成磁碟機代號的）：打得進來、不加兩次，連不上時說得出原因，也不一首一首去等。
use crate::library::{within, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering::SeqCst};
use std::time::{Duration, Instant};

// ---------- 斷線 ----------

/// 每個音樂資料夾現在通不通。斷線的網路資料夾，Windows 問一次就可能卡二十幾秒；
/// 所以讀不到時只確認一次整個資料夾還在不在，不在的話底下的都不再去問。
pub(crate) struct Line(Vec<Root>);

struct Root {
    path: String,
    far: bool,
    state: AtomicU8,
}

const ON: u8 = 0;
/// 一開始就不在
const AWAY: u8 = 1;
/// 做到一半斷的
const LOST: u8 = 2;

impl Line {
    /// `away` 是已經知道不在的。兩個都要是 `normpath` 過的。
    pub fn new(live: &[String], away: &[String]) -> Self {
        let root = |state| move |p: &String| Root { path: p.clone(), far: far(p), state: AtomicU8::new(state) };
        Self(live.iter().map(root(ON)).chain(away.iter().map(root(AWAY))).collect())
    }

    /// 已經知道斷了，不必再問。
    pub fn off(&self, p: &str) -> bool {
        self.0.iter().any(|r| r.state.load(SeqCst) != ON && within(p, &r.path))
    }

    /// 剛才讀不到 `p`：看看是不是整個資料夾都斷了。
    pub fn failed(&self, p: &str) -> bool {
        self.off(p) || self.0.iter().filter(|r| within(p, &r.path)).any(|r| {
            let off = !Path::new(&r.path).is_dir();
            if off {
                r.state.store(LOST, SeqCst);
            }
            off
        })
    }

    /// 已經有人看過，這個資料夾斷了。
    pub fn cut(&self, root: &str) {
        self.0.iter().filter(|r| r.path == root && r.state.load(SeqCst) == ON).for_each(|r| r.state.store(LOST, SeqCst));
    }

    /// 做到一半斷掉的。
    pub fn lost(&self) -> impl Iterator<Item = &String> {
        self.0.iter().filter(|r| r.state.load(SeqCst) == LOST).map(|r| &r.path)
    }

    /// 全部都在網路上：等的是來回的時間，多問幾個不會讓硬碟跳來跳去。
    pub fn far<'a>(&self, mut list: impl Iterator<Item = &'a str>) -> bool {
        list.all(|p| self.0.iter().any(|r| r.far && within(p, &r.path)))
    }
}

/// 在網路上的位置。問的是這台電腦自己的設定，不會去連。
#[cfg(windows)]
fn far(p: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const REMOTE: u32 = 4;
    let b = p.as_bytes();
    if b.get(1) != Some(&b':') {
        return host(p).is_some();
    }
    let root: Vec<u16> = [b[0].into(), b':'.into(), b'\\'.into(), 0].to_vec();
    // SAFETY: 字串以 0 結尾
    unsafe { GetDriveTypeW(root.as_ptr()) == REMOTE }
}

/// 掛載點的記號，系統自己記著。斷線的位置問了可能要等，但最多只有這一次。
#[cfg(target_os = "macos")]
fn far(p: &str) -> bool {
    let Ok(p) = std::ffi::CString::new(p) else { return false };
    // SAFETY: 路徑以 0 結尾；全為 0 是這個結構的合法內容，成功時由系統填好
    unsafe {
        let mut s: libc::statfs = std::mem::zeroed();
        libc::statfs(p.as_ptr(), &mut s) == 0 && s.f_flags & libc::MNT_LOCAL as u32 == 0
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn far(_: &str) -> bool {
    false
}

// ---------- 加資料夾 ----------

/// `\\主機\…` 的主機；`\\?\`、`\\.\` 不是。
fn host(p: &str) -> Option<&str> {
    let name = p.strip_prefix(r"\\")?.split('\\').next()?;
    (!name.is_empty() && name != "?" && name != ".").then_some(name)
}

/// 只寫到主機、沒有分享資料夾的名稱。
fn alone(p: &str) -> Option<&str> {
    host(p).filter(|h| p[2 + h.len()..].chars().all(|c| c == '\\'))
}

/// 使用者打的路徑，整理成存起來的寫法：去掉結尾的分隔符號。不讀硬碟。
pub fn typed(p: &str) -> Result<String> {
    let mut p = if cfg!(windows) { p.replace('/', "\\") } else { p.into() };
    if cfg!(windows) && host(&p).is_some() {
        // 中間多打的 `\` 會讓 Windows 認不得主機
        p = format!(r"\\{}", p[2..].split('\\').filter(|x| !x.is_empty()).collect::<Vec<_>>().join(r"\"));
    }
    // 只打磁碟機代號的是整個磁碟，不是「那個磁碟現在的資料夾」
    if cfg!(windows) && p.len() == 2 && p.ends_with(':') {
        p.push('\\');
    }
    if let Some(h) = alone(&p).filter(|_| cfg!(windows)) {
        return Err(lacks(h));
    }
    if cfg!(target_os = "macos") {
        p = mac(&p)?;
    }
    Ok(Path::new(&p).components().collect::<PathBuf>().to_string_lossy().into_owned())
}

/// Mac 的寫法：`~` 是自己的資料夾；網路位置要先由 Finder 連上，才會出現在 `/Volumes`。
fn mac(p: &str) -> Result<String> {
    if p.starts_with(r"\\") || p.starts_with("//") || p.split_once("://").is_some_and(|(kind, _)| ["smb", "afp", "nfs", "cifs"].iter().any(|k| kind.eq_ignore_ascii_case(k))) {
        return Err(format!("請先在 Finder 按 Cmd+K，連上 {p}，再回來選擇資料夾"));
    }
    match (p.strip_prefix('~'), std::env::var("HOME")) {
        (Some(rest), Ok(home)) if rest.is_empty() || rest.starts_with('/') => Ok(home + rest),
        _ => Ok(p.into()),
    }
}

fn lacks(host: &str) -> String {
    format!("還要加上分享資料夾的名稱。在檔案總管的網址列輸入 \\\\{host}，看得到有哪些；選好再把整個位置貼過來")
}

/// 連不上網路資料夾的原因（Windows 的錯誤代碼）。`far`：路徑在網路上，一般的「沒有權限」多半也是還沒登入。
#[cfg(any(windows, test))]
pub(crate) fn why(dir: &str, code: i32, far: bool) -> Option<String> {
    Some(match code {
        // 帳號密碼不對、要登入、已經用別的帳號連著、Windows 不讓不用密碼的連線
        5 if far => login(dir),
        86 | 1219 | 1272 | 1312 | 1326 | 1327 | 1330 | 1331 | 1907 | 1909 | 2202 => login(dir),
        // 51 對方沒在聽、53 找不到主機、54/59/64/121/1231/1232 線路不通、55 對方已經不在、1222 沒有網路
        51 | 53 | 54 | 55 | 59 | 64 | 121 | 1222 | 1231 | 1232 => format!("連不到這個網路位置：{dir}。請確認那台裝置開著、沒有在待機，也沒有用 USB 接到電腦"),
        67 => format!("那台裝置上沒有這個分享資料夾：{dir}"),
        384 => format!("Windows 不讓這台裝置連線，因為它用的是舊的 SMB 1：{dir}。請先更新那台裝置的韌體"),
        _ => return None,
    })
}

#[cfg(any(windows, test))]
fn login(dir: &str) -> String {
    format!("需要登入：{dir}。請先用檔案總管打開這個位置，輸入帳號密碼並勾選「記住我的認證」，再回來加入")
}

/// 開不起來的資料夾要怎麼說；不是網路的問題時是 None。
#[cfg(windows)]
pub(crate) fn blame(dir: &Path, e: &std::io::Error) -> Option<String> {
    let dir = dir.to_string_lossy();
    why(&dir, e.raw_os_error()?, far(&dir))
}

/// 系統不讓讀和檔案本身的權限不對，是不同的錯誤代碼；前者要到系統設定打開。
#[cfg(any(target_os = "macos", all(unix, test)))]
fn why_mac(dir: &str, code: i32) -> Option<String> {
    const EPERM: i32 = 1;
    // 60 逾時、64 主機沒開、65 找不到路、57 沒連上、70 遠端的檔案代號失效
    Some(match code {
        EPERM => format!("Mac 不讓 Rondo 讀這個資料夾：{dir}。請到「系統設定」→「隱私權與安全性」→「檔案與檔案夾」，打開 Rondo 底下的開關，再試一次"),
        57 | 60 | 64 | 65 | 70 => format!("連不到這個網路位置：{dir}。請確認那台裝置開著、沒有在待機，也沒有用 USB 接到電腦"),
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn blame(dir: &Path, e: &std::io::Error) -> Option<String> {
    why_mac(&dir.to_string_lossy(), e.raw_os_error()?)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn blame(_: &Path, _: &std::io::Error) -> Option<String> {
    None
}

/// 同一個資料夾，換一種寫法打得開的也一樣：磁碟機代號和 `\\主機`、主機名稱和 IP。
#[cfg(windows)]
fn id(p: &Path) -> Option<(u64, u64)> {
    let (disk, file) = crate::watch::folder_id(p)?;
    // 有的裝置不給編號
    (file != 0).then_some((disk.into(), file))
}

#[cfg(not(windows))]
fn id(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).ok().map(|m| (m.dev(), m.ino()))
}

/// `new` 用另一種寫法已經加過：本身、在 `known` 其中一個裡面，或包住它。照字面就看得出來的不算，那樣每首歌只有一個路徑。
/// 編號由對方的裝置給，不一定可靠，所以連裡面有什麼也要一樣。
pub fn twin<'a>(new: &str, known: &'a [String]) -> Option<&'a String> {
    let names = |p: &Path| fs::read_dir(p).ok()?.map(|e| e.ok().map(|e| e.file_name())).collect::<Option<BTreeSet<_>>>();
    let same = |a: &Path, b: &Path| names(a).is_some_and(|x| names(b).is_some_and(|y| x == y));
    let ids = |p: &str| Path::new(p).ancestors().map(|a| (a.to_path_buf(), id(a))).collect::<Vec<_>>();
    let mine = ids(new);
    known.iter().filter(|k| !within(new, k) && !within(k, new)).find(|k| {
        let theirs = ids(k);
        let (Some(a), Some(b)) = (mine.first(), theirs.first()) else { return false };
        let hit = |one: &(PathBuf, Option<(u64, u64)>), up: &[(PathBuf, Option<(u64, u64)>)]| one.1.is_some() && up.iter().any(|x| x.1 == one.1 && same(&x.0, &one.0));
        hit(b, &mine) || hit(a, &theirs) || holds(k, a, same) || holds(new, b, same)
    })
}

/// 往下找最多花這麼久：網路上的大資料夾列一層就要等一次來回。找不完就當作沒有，和以前一樣。
const SEEK: Duration = Duration::from_secs(10);

/// `one` 是不是 `root` 底下的某個資料夾，只是換一種寫法（對應成磁碟機代號的子資料夾）。
/// 只看同一個磁碟的；上層的清單就有修改時間，相同的才去問編號，不必每個都打開。
fn holds(root: &str, one: &(PathBuf, Option<(u64, u64)>), same: impl Fn(&Path, &Path) -> bool) -> bool {
    let (Some(own), Some(at)) = (one.1, fs::metadata(&one.0).and_then(|m| m.modified()).ok()) else { return false };
    // 同一個磁碟機代號、同一個分享裡的，照字面比就夠了
    let top = |p: &Path| p.components().next().map(|c| c.as_os_str().to_ascii_lowercase());
    if cfg!(windows) && top(Path::new(root)) == top(&one.0) || id(Path::new(root)).is_none_or(|r| r.0 != own.0) {
        return false;
    }
    let (began, mut stack) = (Instant::now(), vec![PathBuf::from(root)]);
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            if began.elapsed() > SEEK {
                return false;
            }
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            if e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t == at) && id(&p) == Some(own) && same(&p, &one.0) {
                return true;
            }
            stack.push(p);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_host_is_not_enough() {
        for p in [r"\\LUMIN-L2", r"\\LUMIN-L2\", r"\\192.168.1.9\\"] {
            assert!(alone(p).is_some(), "{p}");
        }
        for p in [r"\\LUMIN-L2\Music", r"\\LUMIN-L2\Music\", r"\\?\C:\音樂", r"\\.\x", r"C:\", r"\LUMIN-L2", r"\\", "/音樂"] {
            assert!(alone(p).is_none(), "{p}");
        }
        assert_eq!(alone(r"\\LUMIN-L2\"), Some("LUMIN-L2"));
    }

    #[cfg(windows)]
    #[test]
    fn network_places_are_written_one_way() {
        assert_eq!(typed(r"//LUMIN-L2/Music/").unwrap(), r"\\LUMIN-L2\Music\");
        for p in [r"\\LUMIN-L2\Music", r"\\LUMIN-L2\Music\", r"\\LUMIN-L2\\Music\.\"] {
            assert_eq!(typed(p).unwrap(), r"\\LUMIN-L2\Music\", "{p}");
        }
        assert_eq!(typed(r"\\LUMIN-L2\Music\FLAC\").unwrap(), r"\\LUMIN-L2\Music\FLAC");
        assert_eq!((typed("Z:/").unwrap(), typed("Z:").unwrap()), (r"Z:\".into(), r"Z:\".into()));
        assert!(typed("//LUMIN-L2").unwrap_err().contains(r"\\LUMIN-L2"));
        assert!(far(r"\\LUMIN-L2\Music\") && !far(r"C:\") && !far(r"\\?\C:\"));
    }

    #[test]
    fn network_errors_say_what_to_do() {
        let d = r"\\LUMIN-L2\Music";
        assert!(why(d, 1326, true).unwrap().starts_with("需要登入") && why(d, 5, true).unwrap().starts_with("需要登入"));
        // 本機資料夾的「沒有權限」不是登入的問題
        assert_eq!(why(r"D:\", 5, false), None);
        assert!(why(d, 53, true).unwrap().starts_with("連不到") && why(d, 67, true).unwrap().starts_with("那台裝置上沒有"));
        assert!(why(d, 384, true).unwrap().contains("SMB 1") && why(d, 2, true).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn mac_network_places_go_through_finder() {
        for p in ["smb://LUMIN-L2/Music", "SMB://192.168.1.9", r"\\LUMIN-L2\Music", "//LUMIN-L2/Music"] {
            assert!(mac(p).unwrap_err().contains("Cmd+K"), "{p}");
        }
        for p in ["/Volumes/Music", "/Users/x/a://b", "~別人/音樂"] {
            assert_eq!(mac(p).unwrap(), p);
        }
        let home = std::env::var("HOME").unwrap();
        assert_eq!((mac("~").unwrap(), mac("~/音樂").unwrap()), (home.clone(), home + "/音樂"));
        assert!(why_mac("/Users/x/Documents", 1).unwrap().starts_with("Mac 不讓") && why_mac("/Volumes/Music", 60).unwrap().starts_with("連不到"));
        assert!(why_mac("/Users/x", 13).is_none() && why_mac("/Users/x", 2).is_none());
    }

    /// 斷了之後不再去問；恢復由之後的檢查處理。
    #[test]
    fn a_dropped_folder_is_asked_once() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |p: &str| tmp.path().join(p).to_str().unwrap().to_string();
        let (a, b) = (at("網路"), at("本機"));
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        let line = Line::new(&[a.clone(), b.clone()], &[at("本來就不在")]);
        let song = at("網路") + std::path::MAIN_SEPARATOR_STR + "1.flac";
        assert!(!line.failed(&song) && !line.off(&song), "只有一首讀不到");
        fs::remove_dir(&a).unwrap();
        assert!(line.failed(&song));
        fs::create_dir(&a).unwrap();
        assert!(line.off(&song) && !line.off(&b));
        assert!(line.off(&(at("本來就不在") + std::path::MAIN_SEPARATOR_STR + "1.flac")));
        assert_eq!(line.lost().collect::<Vec<_>>(), [&a]);
    }

    /// 同一個地方換一種寫法再加一次，每首歌會變成兩首。
    #[cfg(unix)]
    #[test]
    fn one_folder_is_not_added_twice() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |p: &str| tmp.path().join(p).to_str().unwrap().to_string();
        fs::create_dir_all(at("nas/Music/FLAC")).unwrap();
        fs::create_dir_all(at("別的/FLAC")).unwrap();
        std::os::unix::fs::symlink(at("nas/Music"), at("z")).unwrap();
        let known = [at("別的"), at("nas/Music")];
        assert_eq!(twin(&at("z"), &known), Some(&known[1]));
        assert_eq!(twin(&at("z/FLAC"), &known), Some(&known[1]), "在裡面");
        assert_eq!(twin(&at("z"), &[at("nas/Music/FLAC")]), Some(&at("nas/Music/FLAC")), "包住它");
        // 裡面的子資料夾有自己的寫法：對應成磁碟機代號的
        std::os::unix::fs::symlink(at("nas/Music/FLAC"), at("y")).unwrap();
        fs::write(at("nas/Music/FLAC/1.flac"), "").unwrap();
        assert_eq!(twin(&at("y"), &known), Some(&known[1]), "子資料夾");
        assert_eq!(twin(&at("nas/Music"), &[at("y")]), Some(&at("y")), "反過來，包住它");
        fs::create_dir_all(at("別的/深/FLAC")).unwrap();
        fs::copy(at("nas/Music/FLAC/1.flac"), at("別的/深/FLAC/1.flac")).unwrap();
        assert_eq!(twin(&at("y"), &known[..1]), None, "另外一份複製品");
        // 照字面就看得出來的，照舊可以加
        assert_eq!(twin(&at("nas/Music/FLAC"), &known), None);
        assert_eq!(twin(&at("別的/FLAC"), &known[..1]), None);
        fs::create_dir_all(at("新的/FLAC")).unwrap();
        assert_eq!(twin(&at("新的"), &known), None);
    }
}
