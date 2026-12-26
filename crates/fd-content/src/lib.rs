//! filedesk 본문 색인 — 「문서 본문까지」를 모든 드라이브에서 바로 찾으려고.
//!
//! tantivy 색인 하나에 문서마다 경로 · 고친 때 · 크기 · 두 글자 조각(`tokenizer`) · 본문(저장)을 둔다.
//! 찾을 때는 조각으로 후보를 받고, 저장된 본문으로 정말 들어 있는지 확인하며 맞은 곳 앞뒤(`text::snippet`)를 만든다 —
//! 그래서 결과가 그 자리 본문 찾기와 같다.
//!
//! 사용자 권한으로만 돈다 (관리자 서비스는 파일 내용을 열지 않는다). 자리는 `%LOCALAPPDATA%\kr.seesun.filedesk\content`.
//! 색인은 투영일 뿐이라 지워도 다시 만든다. 쓰는 쪽은 앱 하나, 명령줄은 읽기만 한다.
//! 2026.11.12 : 처음 씀.
//! 2026.12.03 : 켤 때 느림 — 담긴 문서의 (고친 때, 크기)를 장부(`filedesk-ledger.tsv`)에 따로 두고, 조각 합치기 규칙을 바꿨다 (`open`).

pub mod queue;
pub mod tokenizer;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tantivy::collector::TopDocs;
use tantivy::directory::MmapDirectory;
use tantivy::merge_policy::LogMergePolicy;
use tantivy::query::{BooleanQuery, Occur, PhraseQuery, Query, TermQuery};
use tantivy::schema::{Field, IndexRecordOption, STORED, STRING, Schema, TEXT, Value};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term, doc};

pub use queue::{ContentStatus, Worker};

/// 색인 판 — 칸을 바꾸면 올린다 (다른 판 색인은 지우고 다시 만든다).
const SCHEMA_VERSION: &str = "1";
/// 담긴 문서의 (고친 때, 크기) 장부. 첫 줄은 그 장부를 쓴 commit 번호, 그 뒤로 `열쇠 \t 고친 때 \t 크기`.
const LEDGER: &str = "filedesk-ledger.tsv";

/// 본문 색인 자리.
pub fn default_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("kr.seesun.filedesk").join("content"))
}

struct Fields {
    path: Field,
    key: Field,
    modified: Field,
    size: Field,
    grams: Field,
    body: Field,
}

fn schema() -> (Schema, Fields) {
    let mut b = Schema::builder();
    let f = Fields {
        path: b.add_text_field("path", STORED),
        key: b.add_text_field("key", STRING | STORED),
        modified: b.add_i64_field("modified", STORED),
        size: b.add_u64_field("size", STORED),
        grams: b.add_text_field("grams", TEXT),
        body: b.add_text_field("body", STORED),
    };
    (b.build(), f)
}

/// 찾은 문서.
#[derive(Debug, Clone)]
pub struct Hit {
    pub path: String,
    pub modified: i64,
    pub size: u64,
    pub snippet: String,
}

pub struct ContentIndex {
    index: Index,
    reader: IndexReader,
    writer: Option<Mutex<IndexWriter>>,
    /// 쓰는 쪽만 — 열쇠 → (고친 때, 크기). 늘 쓰기 잠금(`writer`)을 쥔 채 고쳐 commit 과 어긋나지 않게 한다.
    /// 2026.12.03 : 켤 때마다 문서 3만 개를 견주며 저장된 본문(200MB)을 하나씩 풀었다 (데운 상태 1.4초 · 식은 디스크면 그만큼 읽기).
    ledger: Option<Mutex<HashMap<String, (i64, u64)>>>,
    dir: PathBuf,
    f: Fields,
}

fn err(e: impl std::fmt::Display) -> String {
    format!("본문 색인: {e}")
}

impl ContentIndex {
    /// 연다 (없으면 만든다). `writable` 이 아니면 읽기만 한다 — 앱이 쓰는 동안 명령줄이 읽을 때.
    pub fn open(dir: &Path, writable: bool) -> Result<ContentIndex, String> {
        let stamp = dir.join("filedesk-schema.txt");
        if writable && std::fs::read_to_string(&stamp).ok().as_deref() != Some(SCHEMA_VERSION) {
            let _ = std::fs::remove_dir_all(dir);
        }
        std::fs::create_dir_all(dir).map_err(err)?;
        let (schema, f) = schema();
        let index = match Index::open_or_create(MmapDirectory::open(dir).map_err(err)?, schema.clone()) {
            Ok(i) => i,
            Err(_) if writable => {
                // 칸이 다른 색인 — 지우고 새로
                let _ = std::fs::remove_dir_all(dir);
                std::fs::create_dir_all(dir).map_err(err)?;
                Index::open_or_create(MmapDirectory::open(dir).map_err(err)?, schema).map_err(err)?
            }
            Err(e) => return Err(err(e)),
        };
        if writable {
            let _ = std::fs::write(&stamp, SCHEMA_VERSION);
        }
        let reader = index.reader_builder().reload_policy(ReloadPolicy::OnCommitWithDelay).try_into().map_err(err)?;
        let writer = if writable {
            let w: IndexWriter = index.writer_with_num_threads(1, 50_000_000).map_err(err)?;
            // 2026.12.03 : 기본 규칙은 문서 1만 개 아래 조각을 모두 한 층으로 보아, 작은 commit 8번마다 260MB 조각(9,975개)까지
            //   통째로 다시 썼다 (실측 2.8초 동안 디스크를 크게 쓴다 · 바꾼 뒤 0.0004초). 담는 동안 20초마다 commit 하니 켠 직후에 잦았다.
            //   층을 문서 100개부터 나눠 비슷한 크기끼리만 합치고, 지운 문서가 30% 넘은 조각은 비운다.
            let mut p = LogMergePolicy::default();
            p.set_min_layer_size(100);
            p.set_del_docs_ratio_before_merge(0.3);
            w.set_merge_policy(Box::new(p));
            Some(Mutex::new(w))
        } else {
            None
        };
        let ix = ContentIndex { index, reader, writer, ledger: None, dir: dir.to_path_buf(), f };
        if !writable {
            return Ok(ix);
        }
        let ledger = ix.load_ledger().unwrap_or_else(|| {
            let m = ix.scan_ledger();
            let _ = ix.save_ledger(&m, ix.index.load_metas().map(|x| x.opstamp).unwrap_or(0));
            m
        });
        Ok(ContentIndex { ledger: Some(Mutex::new(ledger)), ..ix })
    }

    fn key(path: &str) -> String {
        fd_index::norm(path)
    }

    /// 장부를 읽는다 — 색인의 마지막 commit 과 같은 번호일 때만 (다르면 쓰다 꺼진 것이라 믿지 않는다).
    fn load_ledger(&self) -> Option<HashMap<String, (i64, u64)>> {
        let s = std::fs::read_to_string(self.dir.join(LEDGER)).ok()?;
        let mut lines = s.lines();
        let stamp: u64 = lines.next()?.trim().parse().ok()?;
        if stamp != self.index.load_metas().ok()?.opstamp {
            return None;
        }
        let mut m = HashMap::new();
        for l in lines {
            // 오른쪽부터 나눈다 — 열쇠(경로)에 탭이 있어도 숫자 둘은 끝에 있다
            let mut it = l.rsplitn(3, '\t');
            let size = it.next()?.parse().ok()?;
            let modified = it.next()?.parse().ok()?;
            let key = it.next()?;
            if key.is_empty() || m.insert(key.to_string(), (modified, size)).is_some() { return None; }
        }
        (m.len() as u64 == self.reader.searcher().num_docs()).then_some(m)
    }

    /// 장부가 없거나 믿을 수 없을 때 — 담긴 문서를 한 번 차례로 읽어 만든다 (처음 한 번 · 꺼지며 어긋난 뒤).
    fn scan_ledger(&self) -> HashMap<String, (i64, u64)> {
        let mut m = HashMap::new();
        let searcher = self.reader.searcher();
        for seg in searcher.segment_readers() {
            let Ok(store) = seg.get_store_reader(10) else { continue };
            for d in store.iter::<TantivyDocument>(seg.alive_bitset()).flatten() {
                let key = d.get_first(self.f.key).and_then(|v| v.as_str());
                let modified = d.get_first(self.f.modified).and_then(|v| v.as_i64());
                let size = d.get_first(self.f.size).and_then(|v| v.as_u64());
                if let (Some(k), Some(mo), Some(sz)) = (key, modified, size) {
                    m.insert(k.to_string(), (mo, sz));
                }
            }
        }
        m
    }

    /// 다 쓴 뒤 이름을 바꾼다 — 쓰다 꺼져도 반쪽 장부가 남지 않게.
    fn save_ledger(&self, m: &HashMap<String, (i64, u64)>, stamp: u64) -> std::io::Result<()> {
        use std::fmt::Write as _;
        let mut s = String::with_capacity(m.len() * 100);
        let _ = writeln!(s, "{stamp}");
        for (k, (mo, sz)) in m {
            if !k.contains('\n') {
                let _ = writeln!(s, "{k}\t{mo}\t{sz}");
            }
        }
        let file = self.dir.join(LEDGER);
        let tmp = self.dir.join(format!("{LEDGER}.tmp"));
        std::fs::write(&tmp, s)?;
        std::fs::rename(tmp, file)
    }

    /// 문서 하나를 넣거나 바꾼다.
    pub fn upsert(&self, path: &str, modified: i64, size: u64, text: &str) -> Result<(), String> {
        let Some(w) = &self.writer else { return Err("읽기 전용으로 열었다".into()) };
        let w = w.lock().map_err(err)?;
        let key = Self::key(path);
        w.delete_term(Term::from_field_text(self.f.key, &key));
        w.add_document(doc!(
            self.f.path => path,
            self.f.key => key.clone(),
            self.f.modified => modified,
            self.f.size => size,
            self.f.grams => tokenizer::index_text(text),
            self.f.body => text,
        ))
        .map_err(err)?;
        if let Some(l) = &self.ledger {
            l.lock().map_err(err)?.insert(key, (modified, size));
        }
        Ok(())
    }

    pub fn remove(&self, path: &str) {
        if let Some(w) = &self.writer
            && let Ok(w) = w.lock()
        {
            let key = Self::key(path);
            w.delete_term(Term::from_field_text(self.f.key, &key));
            if let Some(l) = &self.ledger
                && let Ok(mut l) = l.lock()
            {
                l.remove(&key);
            }
        }
    }

    /// 바뀐 것을 디스크에 쓴다 — 찾기에 보이는 때. 장부도 그 commit 번호로 함께 쓴다.
    pub fn commit(&self) -> Result<(), String> {
        let Some(w) = &self.writer else { return Ok(()) };
        let mut w = w.lock().map_err(err)?;
        let stamp = w.commit().map_err(err)?;
        self.reader.reload().map_err(err)?;
        if let Some(l) = &self.ledger {
            let l = l.lock().map_err(err)?;
            self.save_ledger(&l, stamp).map_err(err)?;
        }
        Ok(())
    }

    fn doc_of(&self, path: &str) -> Option<TantivyDocument> {
        let searcher = self.reader.searcher();
        let q = TermQuery::new(Term::from_field_text(self.f.key, &Self::key(path)), IndexRecordOption::Basic);
        let top = searcher.search(&q, &TopDocs::with_limit(1)).ok()?;
        let (_, addr) = top.first()?;
        searcher.doc(*addr).ok()
    }

    /// 담긴 문서의 (고친 때, 크기). 없으면 None. 쓰는 쪽은 장부에서, 읽기만 하는 쪽은 저장된 문서에서.
    pub(crate) fn indexed_paths(&self) -> Vec<String> {
        self.ledger.as_ref().map(|l| l.lock().unwrap().keys().cloned().collect()).unwrap_or_default()
    }

    pub fn lookup(&self, path: &str) -> Option<(i64, u64)> {
        if let Some(l) = &self.ledger {
            return l.lock().ok()?.get(&Self::key(path)).copied();
        }
        let d = self.doc_of(path)?;
        let m = d.get_first(self.f.modified).and_then(|v| v.as_i64())?;
        let s = d.get_first(self.f.size).and_then(|v| v.as_u64())?;
        Some((m, s))
    }

    /// 담긴 문서의 (고친 때, 크기, 본문). 없으면 None — `fd text` 가 파일을 다시 열지 않고 본문을 낸다.
    /// 고친 때 · 크기가 지금 파일과 다르면 낡은 본문이니, 부르는 쪽이 견주고 그 자리에서 뽑는다.
    pub fn body(&self, path: &str) -> Option<(i64, u64, String)> {
        let d = self.doc_of(path)?;
        let m = d.get_first(self.f.modified).and_then(|v| v.as_i64())?;
        let s = d.get_first(self.f.size).and_then(|v| v.as_u64())?;
        let b = d.get_first(self.f.body).and_then(|v| v.as_str())?.to_string();
        Some((m, s, b))
    }

    /// 담긴 문서 수.
    pub fn count(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// 찾는 말(소문자)이 본문에 다 든 문서. 색인으로 좁힐 수 없는 말뿐이면(모두 한 글자) None — 부르는 쪽이 그 자리에서 읽는다.
    pub fn search(&self, terms: &[String], limit: usize) -> Option<Vec<Hit>> {
        self.search_where(terms, limit, |_| true).map(|(hits, _)| hits)
    }

    /// 제외 폴더와 검색 범위는 결과 수를 세거나 본문 조각을 만들기 전에 검사한다.
    pub fn search_where(&self, terms: &[String], limit: usize, accept: impl Fn(&str) -> bool) -> Option<(Vec<Hit>, bool)> {
        let mut parts: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for t in terms {
            for run in tokenizer::query_runs(t) {
                let q: Box<dyn Query> = if run.len() == 1 {
                    Box::new(TermQuery::new(Term::from_field_text(self.f.grams, &run[0]), IndexRecordOption::Basic))
                } else {
                    Box::new(PhraseQuery::new(run.iter().map(|g| Term::from_field_text(self.f.grams, g)).collect()))
                };
                parts.push((Occur::Must, q));
            }
        }
        if parts.is_empty() {
            return None;
        }
        let q = BooleanQuery::new(parts);
        let searcher = self.reader.searcher();
        let budget = limit.saturating_mul(2).max(10);
        let top = searcher.search(&q, &TopDocs::with_limit(budget.saturating_add(1))).ok()?;
        let mut more = top.len() > budget;
        let mut out = Vec::new();
        for (_, addr) in top.into_iter().take(budget) {
            let Ok(d) = searcher.doc::<TantivyDocument>(addr) else { continue };
            let Some(path) = d.get_first(self.f.path).and_then(|v| v.as_str()) else { continue };
            if !accept(path) { continue; }
            let body = d.get_first(self.f.body).and_then(|v| v.as_str()).unwrap_or("");
            let Some(snippet) = fd_core::text::snippet(body, terms) else { continue };
            let path = path.to_string();
            let modified = d.get_first(self.f.modified).and_then(|v| v.as_i64()).unwrap_or(0);
            let size = d.get_first(self.f.size).and_then(|v| v.as_u64()).unwrap_or(0);
            if out.len() == limit {
                more = true;
                break;
            }
            out.push(Hit { path, modified, size, snippet });
        }
        Some((out, more))
    }

    /// 다 지운다 (다시 만들기).
    pub fn clear(&self) -> Result<(), String> {
        let Some(w) = &self.writer else { return Ok(()) };
        let mut w = w.lock().map_err(err)?;
        w.delete_all_documents().map_err(err)?;
        let stamp = w.commit().map_err(err)?;
        self.reader.reload().map_err(err)?;
        if let Some(l) = &self.ledger {
            let mut l = l.lock().map_err(err)?;
            l.clear();
            self.save_ledger(&l, stamp).map_err(err)?;
        }
        Ok(())
    }

    #[allow(dead_code)]
    fn index(&self) -> &Index {
        &self.index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_ledger_is_rebuilt_and_scope_is_checked_before_limit() {
        let d = std::env::temp_dir().join(format!("fd-ledger-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        {
            let ix = ContentIndex::open(&d, true).unwrap();
            ix.upsert(r"C:\private\a.txt", 1, 1, "report").unwrap();
            ix.upsert(r"C:\public\b.txt", 2, 2, "report").unwrap();
            ix.commit().unwrap();
            let (hits, more) = ix.search_where(&["report".into()], 1, |p| p.contains("public")).unwrap();
            assert!(!more);
            assert!(ix.search_where(&["report".into()], 1, |_| true).unwrap().1);
            assert_eq!(hits[0].path, r"C:\public\b.txt");
            let ledger = std::fs::read_to_string(d.join(LEDGER)).unwrap();
            std::fs::write(d.join(LEDGER), ledger.lines().next().unwrap()).unwrap();
            assert!(ix.load_ledger().is_none());
        }
        let ix = ContentIndex::open(&d, true).unwrap();
        assert_eq!(ix.indexed_paths().len(), 2);
        drop(ix);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn finds_substrings_like_live_search() {
        let dir = std::env::temp_dir().join(format!("fd-content-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ix = ContentIndex::open(&dir, true).unwrap();
        ix.upsert(r"C:\가\보고.docx", 10, 100, "이 사업은 산림재난 예방을 다룬다").unwrap();
        ix.upsert(r"C:\가\계획.hwpx", 20, 200, "산림재난 대응 계획").unwrap();
        ix.upsert(r"C:\가\다른.txt", 30, 300, "관계없는 글 산림 재난").unwrap();
        ix.commit().unwrap();
        ix.reader.reload().unwrap();
        let names = |terms: &[&str]| {
            let t: Vec<String> = terms.iter().map(|s| s.to_string()).collect();
            let mut v: Vec<String> = ix.search(&t, 10).unwrap().into_iter().map(|h| h.path).collect();
            v.sort();
            v
        };
        assert_eq!(names(&["산림재난"]), [r"C:\가\계획.hwpx", r"C:\가\보고.docx"]);
        assert_eq!(names(&["림재난"]), [r"C:\가\계획.hwpx", r"C:\가\보고.docx"]);
        assert_eq!(names(&["산림재난", "대응"]), [r"C:\가\계획.hwpx"]);
        // 띄어 쓴 「산림 재난」은 「산림재난」과 다르다 (그 자리 찾기와 같다)
        assert_eq!(names(&["산림", "재난"]).len(), 3);
        // 한 글자는 색인으로 좁히지 못한다
        assert!(ix.search(&["가".to_string()], 10).is_none());
        assert_eq!(ix.lookup(r"c:\가\계획.HWPX"), Some((20, 200)));
        assert_eq!(ix.body(r"C:\가\계획.hwpx").map(|b| b.2), Some("산림재난 대응 계획".into()));
        // 바꾸면 하나만 남는다
        ix.upsert(r"C:\가\계획.hwpx", 21, 201, "다른 내용").unwrap();
        ix.remove(r"C:\가\보고.docx");
        ix.commit().unwrap();
        ix.reader.reload().unwrap();
        assert!(names(&["산림재난"]).is_empty());
        assert_eq!(ix.count(), 2);
        drop(ix);
        // 다시 열면 장부에서 — 본문을 풀지 않고 같은 답
        let ix = ContentIndex::open(&dir, true).unwrap();
        assert_eq!(ix.lookup(r"C:\가\계획.hwpx"), Some((21, 201)));
        assert_eq!(ix.lookup(r"C:\가\보고.docx"), None);
        drop(ix);
        // 장부가 commit 과 어긋나면(쓰다 꺼짐) 믿지 않고 담긴 문서에서 다시 만든다
        std::fs::write(dir.join(LEDGER), "999999\nc:\\가\\보고.docx\t10\t100\n").unwrap();
        let ix = ContentIndex::open(&dir, true).unwrap();
        assert_eq!(ix.lookup(r"C:\가\보고.docx"), None);
        assert_eq!(ix.lookup(r"C:\가\다른.txt"), Some((30, 300)));
        drop(ix);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
