//! 線上更新的連線與簽章檢查，用 Tauri 官方的 updater。要不要接受由 `rondo_core::update` 決定，安裝由 `rondo_core::guard` 動手。
use rondo_core::update::{Found, Setup, Source, Wait, LARGEST};
use reqwest::redirect::Policy;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Url};
use tauri_plugin_updater::{Update, UpdaterExt};

/// 編譯時放進來的公鑰與網址；沒有設定就是 `None`，沒有更新功能。
pub fn setup() -> Option<Setup> {
    Setup::parse(include_str!(concat!(env!("OUT_DIR"), "/update.json")))
}

/// 官方 updater 的設定。簽章裡一定要有版本，而且要和更新資訊說的相同。
pub fn config(s: &Setup) -> serde_json::Value {
    serde_json::json!({"pubkey": s.key, "endpoints": [], "requireSignedVersion": true})
}

pub struct Online {
    app: AppHandle,
    hosts: Vec<String>,
    found: Mutex<Option<Update>>,
}

impl Online {
    pub fn new(app: AppHandle, s: &Setup) -> Self {
        Self { app, hosts: s.hosts.clone(), found: Mutex::default() }
    }

    fn keep(&self, u: Option<Update>) {
        *self.found.lock().unwrap_or_else(|e| e.into_inner()) = u;
    }
}

impl Source for Online {
    fn check<'a>(&'a self, feed: &'a str) -> Wait<'a, Option<Found>> {
        Box::pin(async move {
            self.keep(None);
            let feed = Url::parse(feed).map_err(|e| e.to_string())?;
            let mut hosts = self.hosts.clone();
            hosts.extend(feed.host_str().map(str::to_string));
            let updater = self.app.updater_builder().endpoints(vec![feed]).map_err(|e| e.to_string())?.timeout(Duration::from_secs(30))
                .configure_client(move |c| {
                    let hosts = hosts.clone();
                    // 轉址只能到設定裡的網域，而且一律 HTTPS
                    c.https_only(true).referer(false).connect_timeout(Duration::from_secs(15)).read_timeout(Duration::from_secs(60)).redirect(Policy::custom(move |a| {
                        if a.previous().len() > 5 {
                            a.error("轉址太多次")
                        } else if a.url().host_str().is_some_and(|h| hosts.iter().any(|x| x == h)) {
                            a.follow()
                        } else {
                            a.error("轉到不認得的網域")
                        }
                    }))
                }).build().map_err(|e| e.to_string())?;
            let Some(u) = updater.check().await.map_err(|e| e.to_string())? else { return Ok(None) };
            let f = Found { version: u.version.clone(), url: u.download_url.to_string(), signature: u.signature.clone(), notes: u.body.clone().unwrap_or_default().chars().take(4000).collect() };
            self.keep(Some(u));
            Ok(Some(f))
        })
    }

    fn fetch<'a>(&'a self, step: &'a (dyn Fn(u64, Option<u64>) -> bool + Send + Sync)) -> Wait<'a, Vec<u8>> {
        Box::pin(async move {
            let u = self.found.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or("沒有新版")?;
            let (done, stop) = (AtomicU64::new(0), AtomicBool::new(false));
            let get = u.download(|n, total| {
                let now = done.fetch_add(n as u64, Ordering::SeqCst) + n as u64;
                if !step(now, total) {
                    stop.store(true, Ordering::SeqCst);
                }
            }, || {});
            let watch = async {
                while !stop.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            tokio::select! {
                r = get => r.map_err(|e| e.to_string()),
                _ = watch => Err(format!("更新檔超過 {} MB", LARGEST >> 20)),
            }
        })
    }
}
