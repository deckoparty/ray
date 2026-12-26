//! 본문 색인을 채우는 뒷일.
//!
//! - 할 일 줄이 둘이다: 빠른 문서(hwpx · docx · pptx · xlsx · txt · md · csv)와 pdf. pdf 는 한 개에 수 초가 걸려
//!   (2026.11.11 실측: pdf 74개 305초 · 나머지 246개 4초) 빠른 문서를 막지 않게 따로, 스레드 둘까지만 쓴다.
//! - 이미 담긴 문서(고친 때 · 크기가 같다)는 건너뛴다 — 껐다 켜도 이어서 한다.
//! - 뽑다가 앱이 죽은 파일은 다음에 건너뛴다 (`current-N.txt` 에 적어 두고, 켤 때 남아 있으면 「못 뽑는 파일」로 옮긴다).
//!   비정상 종료만 failed.txt에 격리한다. 일반 추출 실패는 지연 재시도 후 다음 실행에서 다시 본다.
//! - 「잠시 멈춤」이면 쉰다. 스레드는 시작할 때 `on_thread` 로 우선순위를 낮춘다 (화면 쪽이 넘긴다).
//! - 바뀐 것은 20초마다 한 번 commit 한다.

mod schedule;
use schedule::{Job, Schedule};
use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use fd_index::scope::Scope;
use serde::Serialize;

use crate::ContentIndex;

const PDF_WORKERS: usize = 2;
const COMMIT_EVERY: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentStatus {
    /// 담긴 문서 수.
    pub indexed: u64,
    /// 남은 일 (pdf 포함).
    pub queued: u64,
    pub pdf_left: u64,
    pub failed: u64,
    pub paused: bool,
}

struct Inner {
    index: Arc<ContentIndex>,
    dir: PathBuf,
    schedule: Mutex<Schedule>,
    scope: RwLock<Scope>,
    paused: AtomicBool,
    stop: AtomicBool,
    dirty: AtomicBool,
    committing: AtomicBool,
    done: AtomicU64,
}

#[derive(Clone)]
pub struct Worker {
    inner: Arc<Inner>,
}

fn fail_key(path: &str, modified: i64) -> String {
    format!("{}|{modified}", fd_index::norm(path))
}

impl Worker {
    fn new(index: Arc<ContentIndex>, dir: PathBuf, scope: Scope) -> Worker {
        Worker {
            inner: Arc::new(Inner {
                index,
                dir,
                schedule: Mutex::default(),
                scope: RwLock::new(scope),
                paused: AtomicBool::new(false),
                stop: AtomicBool::new(false),
                dirty: AtomicBool::new(false),
                committing: AtomicBool::new(false),
                done: AtomicU64::new(0),
            }),
        }
    }

    pub fn pending_commit(&self) -> bool {
        self.inner.dirty.load(Ordering::Acquire) || self.inner.committing.load(Ordering::Acquire)
    }

    /// 뒷일을 시작한다. `dir` 은 기록(`failed.txt` · `current-N.txt`) 자리.
    pub fn start(index: Arc<ContentIndex>, dir: PathBuf, scope: Scope, on_thread: fn()) -> Worker {
        let _ = std::fs::create_dir_all(&dir);
        let mut failed: HashSet<String> = std::fs::read_to_string(dir.join("failed.txt")).unwrap_or_default().lines().map(str::to_string).collect();
        // 뽑다가 죽은 파일
        for i in 0..=PDF_WORKERS {
            let f = dir.join(format!("current-{i}.txt"));
            if let Ok(s) = std::fs::read_to_string(&f) {
                if !s.trim().is_empty() {
                    failed.insert(s.trim().to_string());
                    let _ = append(&dir.join("failed.txt"), s.trim());
                }
                let _ = std::fs::remove_file(&f);
            }
        }
        let w = Self::new(index, dir, scope);
        w.inner.schedule.lock().unwrap().failed = failed;
        w.purge_excluded();
        for slot in 0..=PDF_WORKERS {
            let me = w.clone();
            let _ = std::thread::Builder::new().name(format!("fd-content-{slot}")).spawn(move || {
                on_thread();
                me.run(slot);
            });
        }
        let me = w.clone();
        let _ = std::thread::Builder::new().name("fd-content-commit".into()).spawn(move || me.committer());
        w
    }

    /// 이 문서를 담을 일감으로 받는다 (담을 만하고 · 범위 안이고 · 아직 안 담겼으면).
    pub fn offer(&self, path: &str, ext: &str, size: u64, modified: i64) {
        if !fd_core::text::worth(ext, size) {
            return;
        }
        let key = fd_index::norm(path);
        let scope = self.inner.scope.read().unwrap();
        if scope.no_content(&key) { return; }
        let mut q = self.inner.schedule.lock().unwrap();
        if q.failed.contains(&fail_key(path, modified)) { return; }
        if self.inner.index.lookup(path) == Some((modified, size)) {
            q.cancel(&key);
        } else {
            q.offer(path, ext == "pdf", modified, size);
        }
    }

    pub fn offer_path(&self, path: &str) {
        match fd_core::list::entry_at(std::path::Path::new(path)) {
            Some(e) if eligible(&e) => self.offer(&e.path, &e.ext, e.size, e.modified),
            _ => self.forget(path),
        }
    }

    pub fn forget(&self, path: &str) {
        let mut q = self.inner.schedule.lock().unwrap();
        q.cancel(&fd_index::norm(path));
        self.remove_indexed(path);
    }

    fn remove_indexed(&self, path: &str) {
        if self.inner.index.lookup(path).is_some() {
            self.inner.index.remove(path);
            self.inner.dirty.store(true, Ordering::Relaxed);
        }
    }

    pub fn set_scope(&self, scope: Scope) {
        *self.inner.scope.write().unwrap() = scope;
        self.purge_excluded();
    }

    fn purge_excluded(&self) {
        let scope = self.inner.scope.read().unwrap();
        let mut q = self.inner.schedule.lock().unwrap();
        let excluded: Vec<_> = q.latest.keys().filter(|p| scope.no_content(p)).cloned().collect();
        for path in excluded { q.cancel(&path); }
        for path in self.inner.index.indexed_paths() {
            if scope.no_content(&path) { self.remove_indexed(&path); }
        }
    }

    /// 완주한 볼륨에서만 사라진 문서를 찾는다. 변경 기록은 열거 뒤 다시 적용한다.
    pub fn inventory(&self) -> HashSet<String> {
        let q = self.inner.schedule.lock().unwrap();
        self.inner.index.indexed_paths().into_iter().chain(q.latest.keys().cloned()).collect()
    }

    pub fn pause(&self, on: bool) {
        self.inner.paused.store(on, Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        let _ = self.inner.index.commit();
    }

    pub fn status(&self) -> ContentStatus {
        let q = self.inner.schedule.lock().unwrap();
        ContentStatus {
            indexed: self.inner.index.count(),
            queued: q.latest.len() as u64,
            pdf_left: q.pdf,
            failed: q.failed.len() as u64,
            paused: self.inner.paused.load(Ordering::Relaxed),
        }
    }

    /// 다 지우고 처음부터 (일감은 부르는 쪽이 다시 준다).
    pub fn clear(&self) {
        let mut q = self.inner.schedule.lock().unwrap();
        q.clear();
        let _ = std::fs::remove_file(self.inner.dir.join("failed.txt"));
        let _ = self.inner.index.clear();
    }

    pub fn index(&self) -> &Arc<ContentIndex> {
        &self.inner.index
    }

    /// 0 번은 빠른 문서, 나머지는 pdf.
    fn run(&self, slot: usize) {
        let current = self.inner.dir.join(format!("current-{slot}.txt"));
        while !self.inner.stop.load(Ordering::Relaxed) {
            if self.inner.paused.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            let job = self.inner.schedule.lock().unwrap().pop(slot != 0, Instant::now());
            let Some(job) = job else {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            };
            let key = fail_key(&job.path, job.modified);
            let _ = std::fs::write(&current, &key);
            let text = fd_core::text::extract(std::path::Path::new(&job.path));
            let _ = std::fs::remove_file(&current);
            self.finish(job, text);
            self.inner.done.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn finish(&self, job: Job, text: Option<String>) {
        let key = fd_index::norm(&job.path);
        let entry = fd_core::list::entry_at(std::path::Path::new(&job.path));
        let scope = self.inner.scope.read().unwrap();
        let mut q = self.inner.schedule.lock().unwrap();
        if !q.current(&key, &job) { return; }
        let Some(e) = entry.filter(|e| eligible(e) && !scope.no_content(&key)) else {
            q.cancel(&key);
            self.remove_indexed(&key);
            return;
        };
        if (e.modified, e.size) != (job.modified, job.size) {
            q.offer(&job.path, job.pdf, e.modified, e.size);
            return;
        }
        match text {
            Some(t) if t.trim().is_empty() => {
                self.remove_indexed(&key);
                q.cancel(&key);
            }
            Some(t) if self.inner.index.upsert(&job.path, job.modified, job.size, &t).is_ok() => {
                self.inner.dirty.store(true, Ordering::Relaxed);
                q.cancel(&key);
            }
            _ => {
                self.remove_indexed(&key);
                q.failed_attempt(&key, Instant::now());
            }
        }
    }

    fn committer(&self) {
        let mut last = Instant::now();
        while !self.inner.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_secs(1));
            if self.inner.dirty.load(Ordering::Acquire)
                && (last.elapsed() >= COMMIT_EVERY || self.inner.schedule.lock().unwrap().latest.is_empty())
            {
                self.inner.committing.store(true, Ordering::Release);
                self.inner.dirty.store(false, Ordering::Release);
                if self.inner.index.commit().is_err() {
                    self.inner.dirty.store(true, Ordering::Release);
                }
                self.inner.committing.store(false, Ordering::Release);
                last = Instant::now();
            }
        }
    }
}

fn eligible(e: &fd_core::list::Entry) -> bool {
    !e.is_dir && e.attrs & (fd_core::list::ATTR_HIDDEN | fd_core::list::ATTR_SYSTEM) == 0
        && fd_core::text::worth(&e.ext, e.size)
}

fn append(file: &std::path::Path, line: &str) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(file)?;
    writeln!(f, "{line}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusion_cancels_pending_jobs_and_purges_old_hits() {
        let dir = std::env::temp_dir().join(format!("fd-worker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ix = Arc::new(ContentIndex::open(&dir, true).unwrap());
        let w = Worker::new(ix.clone(), dir.clone(), Scope::default());
        let path = r"C:\Private\report.txt";
        ix.upsert(path, 1, 10, "old text").unwrap();
        ix.commit().unwrap();
        w.offer(path, "txt", 20, 2);
        let job = w.inner.schedule.lock().unwrap().pop(false, Instant::now()).unwrap();
        w.set_scope(Scope::new(None, &[r"c:\PRIVATE".into()]));
        assert_eq!(w.status().queued, 0);
        w.finish(job, Some("outdated text".into()));
        assert!(w.inventory().is_empty());
        assert!(w.pending_commit());
        ix.commit().unwrap();
        assert!(ix.search(&["text".into()], 10).unwrap().is_empty());
        w.offer(path, "txt", 21, 3);
        assert_eq!(w.status().queued, 0);
        w.set_scope(Scope::default());
        w.offer(path, "txt", 21, 3);
        assert_eq!(w.status().queued, 1);
        w.forget(path);
        assert_eq!(w.status().queued, 0);
        drop(w);
        drop(ix);
        let _ = std::fs::remove_dir_all(dir);
    }
}
