//! 正在用硬碟做大事的工作：掃描、備份、還原。做的時候響度分析與線上資料補齊會讓路，程式也不會自動結束。
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Default)]
pub struct Jobs(AtomicUsize, AtomicUsize);

/// 一件進行中的工作；放掉就算做完，出錯中斷也一樣。
pub struct Job(Arc<Jobs>);

impl Jobs {
    pub fn start(self: &Arc<Self>) -> Job {
        // 先記正在做，`done` 才不會看到新的件數卻以為沒有人在做
        self.0.fetch_add(1, Ordering::SeqCst);
        self.1.fetch_add(1, Ordering::SeqCst);
        Job(self.clone())
    }

    /// 做完過幾件；正在做的時候沒有。
    pub fn done(&self) -> Option<usize> {
        let n = self.1.load(Ordering::SeqCst);
        (!self.any() && n == self.1.load(Ordering::SeqCst)).then_some(n)
    }

    pub fn any(&self) -> bool {
        self.0.load(Ordering::SeqCst) > 0
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.0 .0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_every_job() {
        let j = Arc::new(Jobs::default());
        let (a, b) = (j.start(), j.start());
        drop(a);
        assert!(j.any());
        drop(b);
        assert!(!j.any());
    }

    #[test]
    fn a_finished_job_is_noticed() {
        let j = Arc::new(Jobs::default());
        let before = j.done();
        let a = j.start();
        assert_eq!((before, j.done()), (Some(0), None));
        drop(a);
        assert_eq!(j.done(), Some(1));
    }
}
