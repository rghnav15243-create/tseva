//! The files appended to the installer exe.
//!
//! Layout after the program's own bytes: for each file `u32 name length, name (UTF-8, '/'),
//! u64 size, bytes`; then a 16-byte footer `u64 offset of the first file, b"TSEVAPK1"`.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"TSEVAPK1";

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}

#[derive(Clone)]
pub struct Payload {
    pub exe: PathBuf,
    /// Where the payload starts: the installer program alone is the bytes before this.
    pub start: u64,
    pub entries: Vec<Entry>,
}

impl Payload {
    pub fn open_self() -> io::Result<Self> {
        Self::open(&std::env::current_exe()?)
    }

    pub fn open(exe: &Path) -> io::Result<Self> {
        let mut f = File::open(exe)?;
        let len = f.metadata()?.len();
        if len < 16 {
            return Err(io::Error::other("no payload"));
        }
        f.seek(SeekFrom::Start(len - 16))?;
        let mut foot = [0u8; 16];
        f.read_exact(&mut foot)?;
        if &foot[8..] != MAGIC {
            return Err(io::Error::other("no payload"));
        }
        let start = u64::from_le_bytes(foot[..8].try_into().unwrap());
        let end = len - 16;
        let mut r = BufReader::new(f);
        r.seek(SeekFrom::Start(start))?;
        let mut pos = start;
        let mut entries = Vec::new();
        while pos < end {
            let mut b4 = [0u8; 4];
            r.read_exact(&mut b4)?;
            let n = u32::from_le_bytes(b4) as usize;
            if n == 0 || n > 4096 {
                return Err(io::Error::other("damaged payload"));
            }
            let mut name = vec![0u8; n];
            r.read_exact(&mut name)?;
            let mut b8 = [0u8; 8];
            r.read_exact(&mut b8)?;
            let size = u64::from_le_bytes(b8);
            let offset = pos + 4 + n as u64 + 8;
            if offset + size > end {
                return Err(io::Error::other("damaged payload"));
            }
            let name = String::from_utf8(name).map_err(|_| io::Error::other("damaged payload"))?;
            // Never write outside the install folder.
            if name.starts_with('/') || name.contains("..") || name.contains(':') || name.contains('\\') {
                return Err(io::Error::other("damaged payload"));
            }
            entries.push(Entry { name, offset, size });
            r.seek(SeekFrom::Start(offset + size))?;
            pos = offset + size;
        }
        Ok(Self { exe: exe.to_path_buf(), start, entries })
    }

    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }

    /// Copies each file under `dir`, calling `progress` with bytes written.
    pub fn extract(&self, dir: &Path, progress: &dyn Fn(u64)) -> io::Result<()> {
        let mut f = File::open(&self.exe)?;
        let mut buf = vec![0u8; 1 << 20];
        for e in &self.entries {
            let out_path = dir.join(e.name.replace('/', "\\"));
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = BufWriter::new(File::create(&out_path)?);
            f.seek(SeekFrom::Start(e.offset))?;
            let mut left = e.size;
            while left > 0 {
                let n = left.min(buf.len() as u64) as usize;
                f.read_exact(&mut buf[..n])?;
                out.write_all(&buf[..n])?;
                left -= n as u64;
                progress(n as u64);
            }
            out.flush()?;
        }
        Ok(())
    }

    /// Writes the installer program alone (without the payload) to `out`: used as uninstall.exe.
    pub fn write_program(&self, out: &Path) -> io::Result<()> {
        let mut f = File::open(&self.exe)?.take(self.start);
        let mut o = BufWriter::new(File::create(out)?);
        io::copy(&mut f, &mut o)?;
        o.flush()
    }
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) -> io::Result<()> {
    let mut items: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    items.sort_by_key(|e| e.file_name());
    for e in items {
        let p = e.path();
        if p.is_dir() {
            walk(&p, base, out)?;
        } else {
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            out.push((rel, p));
        }
    }
    Ok(())
}

/// Writes this program followed by every file under `dir` to `out`.
pub fn pack(dir: &Path, out: &Path) -> io::Result<usize> {
    let mut files = Vec::new();
    walk(dir, dir, &mut files)?;
    let me = std::env::current_exe()?;
    // If this program already carries a payload, copy only the program part.
    let program_len = Payload::open(&me).map(|p| p.start).unwrap_or(std::fs::metadata(&me)?.len());
    let mut o = BufWriter::new(File::create(out)?);
    io::copy(&mut File::open(&me)?.take(program_len), &mut o)?;
    for (name, path) in &files {
        let size = std::fs::metadata(path)?.len();
        o.write_all(&(name.len() as u32).to_le_bytes())?;
        o.write_all(name.as_bytes())?;
        o.write_all(&size.to_le_bytes())?;
        io::copy(&mut File::open(path)?, &mut o)?;
    }
    o.write_all(&program_len.to_le_bytes())?;
    o.write_all(MAGIC)?;
    o.flush()?;
    Ok(files.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_and_extract_round_trip() {
        let base = std::env::temp_dir().join(format!("tseva-pack-{}", std::process::id()));
        let src = base.join("src");
        std::fs::create_dir_all(src.join("models")).unwrap();
        std::fs::write(src.join("tseva.exe"), b"app bytes").unwrap();
        std::fs::write(src.join("models").join("a.onnx"), vec![7u8; 3_000_000]).unwrap();
        let out = base.join("setup.exe");
        assert_eq!(pack(&src, &out).unwrap(), 2);
        let p = Payload::open(&out).unwrap();
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.total_bytes(), 9 + 3_000_000);
        let dst = base.join("dst");
        p.extract(&dst, &|_| {}).unwrap();
        assert_eq!(std::fs::read(dst.join("tseva.exe")).unwrap(), b"app bytes");
        assert_eq!(std::fs::read(dst.join("models").join("a.onnx")).unwrap().len(), 3_000_000);
        p.write_program(&base.join("uninstall.exe")).unwrap();
        assert_eq!(std::fs::metadata(base.join("uninstall.exe")).unwrap().len(), p.start);
        let _ = std::fs::remove_dir_all(&base);
    }
}
