use super::fail_key;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(super) struct Job {
    pub path: String,
    pub modified: i64,
    pub size: u64,
    pub pdf: bool,
    id: u64,
    attempts: usize,
}

// 실행 중인 일도 latest에 둔다. 삭제·재등록·초기화 뒤에는 옛 작업이 결과를 쓸 수 없다.
#[derive(Default)]
pub(super) struct Schedule {
    next: u64,
    pub latest: HashMap<String, Job>,
    ready: [VecDeque<(String, u64)>; 2],
    retry: BTreeMap<(Instant, u64), String>,
    pub failed: HashSet<String>,
    pub pdf: u64,
}

impl Schedule {
    pub fn clear(&mut self) {
        *self = Self {
            next: self.next,
            ..Default::default()
        };
    }

    pub fn cancel(&mut self, key: &str) {
        if let Some(job) = self.latest.remove(key) {
            self.pdf -= job.pdf as u64;
        }
    }

    pub fn current(&self, key: &str, job: &Job) -> bool {
        self.latest.get(key).is_some_and(|j| j.id == job.id)
    }

    pub fn offer(&mut self, path: &str, pdf: bool, modified: i64, size: u64) {
        let key = fd_index::norm(path);
        if self
            .latest
            .get(&key)
            .is_some_and(|j| (j.modified, j.size) == (modified, size))
        {
            return;
        }
        self.cancel(&key);
        self.next += 1;
        let id = self.next;
        self.pdf += pdf as u64;
        self.ready[pdf as usize].push_back((key.clone(), id));
        self.latest.insert(
            key,
            Job {
                id,
                attempts: 0,
                pdf,
                path: path.into(),
                modified,
                size,
            },
        );
    }

    pub fn pop(&mut self, pdf: bool, now: Instant) -> Option<Job> {
        while self
            .retry
            .first_key_value()
            .is_some_and(|((at, _), _)| *at <= now)
        {
            let ((_, id), key) = self.retry.pop_first().unwrap();
            if let Some(j) = self.latest.get(&key).filter(|j| j.id == id) {
                self.ready[j.pdf as usize].push_back((key, id));
            }
        }
        while let Some((key, id)) = self.ready[pdf as usize].pop_front() {
            if let Some(j) = self.latest.get(&key).filter(|j| j.id == id) {
                return Some(j.clone());
            }
        }
        None
    }

    pub fn failed_attempt(&mut self, key: &str, now: Instant) {
        let job = self.latest.get_mut(key).unwrap();
        if let Some(&secs) = [5, 30, 300].get(job.attempts) {
            job.attempts += 1;
            self.retry
                .insert((now + Duration::from_secs(secs), job.id), key.to_string());
        } else {
            self.failed.insert(fail_key(key, job.modified));
            self.cancel(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_wins_even_after_clear_or_delete() {
        let mut q = Schedule::default();
        let now = Instant::now();
        q.offer("A.pdf", true, 1, 100);
        q.offer("a.pdf", true, 2, 100);
        let old = q.pop(true, now).unwrap();
        assert_eq!(old.modified, 2);
        q.offer("a.pdf", true, 3, 100);
        assert!(!q.current("a.pdf", &old));
        let job = q.pop(true, now).unwrap();
        q.clear();
        q.offer("a.pdf", true, 3, 100);
        assert!(!q.current("a.pdf", &job));
        q.cancel("a.pdf");
        assert!(q.pop(true, now).is_none());
        assert_eq!(q.pdf, 0);
    }

    #[test]
    fn delayed_failures_do_not_block_other_documents() {
        let mut q = Schedule::default();
        let mut now = Instant::now();
        q.offer("a.txt", false, 1, 1);
        for secs in [5, 30, 300] {
            assert!(q.pop(false, now).is_some());
            q.failed_attempt("a.txt", now);
            assert!(q.pop(false, now).is_none());
            now += Duration::from_secs(secs);
        }
        assert!(q.pop(false, now).is_some());
        q.failed_attempt("a.txt", now);
        assert!(q.latest.is_empty());
        assert!(q.failed.contains("a.txt|1"));
    }
}
