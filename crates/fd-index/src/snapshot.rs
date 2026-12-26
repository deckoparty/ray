//! 표를 디스크에 쓰고 읽기. 켤 때 이것을 읽어 바로 찾게 하고, 그동안 바뀐 것은 USN 저널(NTFS)이나 다시 훑기로 맞춘다.
//!
//! FDX1 2판: 기준 표 뒤에 바뀐 열쇠와 USN을 묶음 단위로 덧쓴다.
//! 각 묶음에 길이와 CRC32가 있다. 잘린 꼬리는 버리고 손상된 표는 다시 만든다.

use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::table::{Method, Node, Volume};

const MAGIC: &[u8; 4] = b"FDX1";
const VERSION: u32 = 2;

/// 볼륨 뿌리(`C:\`)의 스냅숏 파일 이름 — `c.fdx`.
pub fn file_for(dir: &Path, root: &str) -> PathBuf {
    let letter: String = root
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase();
    dir.join(format!(
        "{}.fdx",
        if letter.is_empty() {
            "vol".into()
        } else {
            letter
        }
    ))
}

#[derive(Default, Debug)]
pub(crate) struct Checkpoint(std::sync::Mutex<Option<Saved>>);

impl Clone for Checkpoint {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[derive(Debug)]
struct Saved {
    file: PathBuf,
    len: u64,
    base_len: u64,
    next_usn: i64,
    changed: std::collections::HashSet<u64>,
}

impl Checkpoint {
    // 최초 구축 중에는 열쇠를 따로 모으지 않는다.
    pub fn changed(&mut self, key: u64) {
        if let Some(s) = self.0.get_mut().unwrap() {
            s.changed.insert(key);
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "색인 스냅숏 손상")
}

// 버퍼 바깥에서 큰 덩어리로 검사한다. 파일 전체를 메모리에 올리지 않는다.
struct Checked<T>(T, crc32fast::Hasher);
impl<T: Write> Write for Checked<T> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}
impl<T: Read> Read for Checked<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
}

fn put_node(w: &mut impl Write, n: &Node) -> io::Result<()> {
    w.write_all(&n.parent.to_le_bytes())?;
    w.write_all(&n.size.to_le_bytes())?;
    w.write_all(&n.modified.to_le_bytes())?;
    w.write_all(&n.created.to_le_bytes())?;
    w.write_all(&n.attrs.to_le_bytes())?;
    w.write_all(&[n.is_dir as u8])?;
    put_str(w, &n.name)
}

fn frame(f: &mut std::fs::File, v: &Volume, delta: Option<&Saved>) -> io::Result<u64> {
    let pos = f.stream_position()?;
    f.write_all(&[0; 12])?;
    let mut checked = Checked(&mut *f, crc32fast::Hasher::new());
    {
        let mut w =
            BufWriter::with_capacity(if delta.is_some() { 65536 } else { 1 << 20 }, &mut checked);
        if delta.is_none() {
            put_str(&mut w, &v.root)?;
            w.write_all(&[if v.method == Method::Ntfs { 1 } else { 2 }])?;
            w.write_all(&v.journal_id.to_le_bytes())?;
        }
        w.write_all(&v.next_usn.to_le_bytes())?;
        w.write_all(&v.updated.to_le_bytes())?;
        w.write_all(&v.next_key.to_le_bytes())?;
        if let Some(s) = delta {
            w.write_all(&(s.changed.len() as u64).to_le_bytes())?;
            for &key in &s.changed {
                w.write_all(&key.to_le_bytes())?;
                let node = v.get(key);
                w.write_all(&[node.is_some() as u8])?;
                if let Some(n) = node {
                    put_node(&mut w, n)?;
                }
            }
        } else {
            w.write_all(&(v.len() as u64).to_le_bytes())?;
            for n in v.iter() {
                w.write_all(&n.key.to_le_bytes())?;
                put_node(&mut w, n)?;
            }
        }
        w.flush()?;
    }
    let crc = checked.1.finalize();
    let end = f.stream_position()?;
    f.seek(SeekFrom::Start(pos))?;
    f.write_all(&(end - pos - 12).to_le_bytes())?;
    f.write_all(&crc.to_le_bytes())?;
    f.sync_data()?;
    Ok(end)
}

pub fn save(v: &Volume, file: &Path) -> io::Result<()> {
    let mut saved = v.checkpoint.0.lock().unwrap();
    if let Some(s) = saved.as_mut()
        && s.file == file
        && std::fs::metadata(file).is_ok_and(|m| m.len() == s.len)
    {
        if s.changed.is_empty() && s.next_usn == v.next_usn {
            return Ok(());
        }
        // 대량 교체 또는 로그 누적 시에는 새 기준 파일로 압축한다.
        if s.changed.len() <= 50_000 && s.len - s.base_len < (s.base_len / 4).clamp(65536, 16 << 20)
        {
            let mut f = std::fs::OpenOptions::new().write(true).open(file)?;
            f.seek(SeekFrom::End(0))?;
            s.len = frame(&mut f, v, Some(s))?;
            s.next_usn = v.next_usn;
            s.changed.clear();
            return Ok(());
        }
    }
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = file.with_extension("fdx.tmp");
    let len = {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(MAGIC)?;
        f.write_all(&VERSION.to_le_bytes())?;
        frame(&mut f, v, None)?
    };
    std::fs::rename(&tmp, file)?;
    *saved = Some(Saved {
        file: file.into(),
        len,
        base_len: len,
        next_usn: v.next_usn,
        changed: Default::default(),
    });
    Ok(())
}

fn apply(r: &mut impl Read, v: &mut Volume, base: bool, bytes: u64) -> io::Result<()> {
    v.next_usn = u64_of(r)? as i64;
    v.updated = u64_of(r)? as i64;
    v.next_key = u64_of(r)?;
    let count = u64_of(r)?;
    if count > bytes / if base { 47 } else { 9 } {
        return Err(invalid());
    }
    if base {
        v.reserve(count.min(2_000_000) as usize);
    }
    for _ in 0..count {
        let key = u64_of(r)?;
        if !base && u8_of(r)? == 0 {
            v.remove(key);
            continue;
        }
        let parent = u64_of(r)?;
        let size = u64_of(r)?;
        let modified = u64_of(r)? as i64;
        let created = u64_of(r)? as i64;
        let attrs = u32_of(r)?;
        let is_dir = u8_of(r)? != 0;
        let name = get_str(r)?;
        v.upsert(Node::new(
            key, parent, &name, size, modified, created, attrs, is_dir,
        ));
    }
    if base && v.len() as u64 != count {
        return Err(invalid());
    }
    Ok(())
}

pub fn load(file: &Path) -> io::Result<Volume> {
    let mut f = std::fs::File::open(file)?;
    let len = f.metadata()?.len();
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)?;
    if &magic != MAGIC || u32_of(&mut f)? != VERSION {
        return Err(invalid());
    }
    let mut vol = None;
    let mut base_len = 0;
    let mut pos = 8;
    while pos < len {
        let base = vol.is_none();
        if len - pos < 12 {
            break;
        }
        let bytes = u64_of(&mut f)?;
        let crc = u32_of(&mut f)?;
        // 덧쓰다가 중단된 마지막 묶음만 버린다. 다음 저장은 전체 교체한다.
        if bytes == 0 || bytes > len - pos - 12 {
            break;
        }
        pos += bytes + 12;
        let checked = Checked((&mut f).take(bytes), crc32fast::Hasher::new());
        let mut r = BufReader::with_capacity(if base { 1 << 20 } else { 65536 }, checked);
        if base {
            let root = get_str(&mut r)?;
            let method = match u8_of(&mut r)? {
                1 => Method::Ntfs,
                2 => Method::Walk,
                _ => return Err(invalid()),
            };
            let mut v = Volume::new(&root, method);
            v.journal_id = u64_of(&mut r)?;
            vol = Some(v);
            base_len = pos;
        }
        apply(&mut r, vol.as_mut().unwrap(), base, bytes)?;
        if !r.buffer().is_empty()
            || r.get_ref().0.limit() != 0
            || r.into_inner().1.finalize() != crc
        {
            return Err(invalid());
        }
    }
    let mut v = vol.ok_or_else(invalid)?;
    if pos == len {
        *v.checkpoint.0.get_mut().unwrap() = Some(Saved {
            file: file.into(),
            len,
            base_len,
            next_usn: v.next_usn,
            changed: Default::default(),
        });
    }
    Ok(v)
}

fn put_str(w: &mut impl Write, s: &str) -> io::Result<()> {
    let b = s.as_bytes();
    let n = u16::try_from(b.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "이름이 너무 길다"))?;
    w.write_all(&n.to_le_bytes())?;
    w.write_all(b)
}

fn get_str(r: &mut impl Read) -> io::Result<String> {
    let mut n = [0u8; 2];
    r.read_exact(&mut n)?;
    let mut b = vec![0u8; u16::from_le_bytes(n) as usize];
    r.read_exact(&mut b)?;
    String::from_utf8(b)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "이름이 UTF-8 이 아니다"))
}

fn u8_of(r: &mut impl Read) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn u32_of(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn u64_of(r: &mut impl Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_replay_and_interrupted_append() {
        let dir = std::env::temp_dir().join(format!("fd-delta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = file_for(&dir, "D:");
        let mut v = Volume::new("D:", Method::Walk);
        for k in 1..101 {
            v.upsert(Node::new(k, 0, &format!("{k}.txt"), 1, 1, 1, 0, false));
        }
        v.next_key = 101;
        save(&v, &f).unwrap();
        let base = std::fs::read(&f).unwrap();
        save(&v, &f).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), base);
        v.remove(1);
        v.upsert(Node::new(2, 0, "new.txt", 8, 2, 2, 0, false));
        v.next_usn = 88;
        save(&v, &f).unwrap();
        let mut bytes = std::fs::read(&f).unwrap();
        assert!(bytes.starts_with(&base) && bytes.len() < base.len() + 200);
        let back = load(&f).unwrap();
        assert_eq!(back.next_usn, 88);
        assert!(back.get(1).is_none());
        assert_eq!(back.find_path(r"D:\new.txt"), Some(2));
        std::fs::write(&f, &bytes[..bytes.len() - 1]).unwrap();
        let interrupted = load(&f).unwrap();
        assert_eq!(interrupted.len(), 100);
        assert_eq!(interrupted.next_usn, 0);
        save(&interrupted, &f).unwrap();
        assert_eq!(load(&f).unwrap().len(), 100);
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&f, &bytes).unwrap();
        assert!(load(&f).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn round_trip_and_reject_broken() {
        let dir = std::env::temp_dir().join(format!("fd-index-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut v = Volume::new("C:\\", Method::Ntfs);
        v.journal_id = 77;
        v.next_usn = 1234;
        v.upsert(Node::new(5, 5, ".", 0, 1, 1, 0x10, true));
        v.upsert(Node::new(40, 5, "보고서_v1.pdf", 99, 10, 20, 0x20, false));
        let f = file_for(&dir, "C:\\");
        assert!(f.ends_with("c.fdx"));
        save(&v, &f).unwrap();
        let back = load(&f).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(
            (back.journal_id, back.next_usn, back.method),
            (77, 1234, Method::Ntfs)
        );
        let n = back.get(40).unwrap();
        assert_eq!(
            (&*n.name, n.size, n.modified, n.created),
            ("보고서_v1.pdf", 99, 10, 20)
        );
        // 잘린 파일은 버린다
        let bytes = std::fs::read(&f).unwrap();
        std::fs::write(&f, &bytes[..bytes.len() - 3]).unwrap();
        assert!(load(&f).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
