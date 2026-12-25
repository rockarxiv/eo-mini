//! The export file: one header line, the manifest, then the blobs.
//!
//! ```text
//! EOM-ITEM {"format":1,"eom":"0.4.0","manifest":{"size":…,"sha256":"…"},"blobs":[…]}\n
//! <the manifest, JSON>
//! <the blobs, one after another: the attachments, then the git bundle>
//! ```
//!
//! The file names no path: a blob is known by its place, so reading one can
//! never write outside where the reader puts it. The header says the format
//! and the eom that wrote it before anything else is read, so an eom that
//! doesn't know the format can say which one does. Everything is checked
//! against the sizes and hashes the header gives.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::attachments::size_text;

/// The format this eom writes, and the newest it reads. Raise it for a
/// change an older eom would get wrong, never for one it can ignore.
pub const FORMAT: u32 = 1;

const MAGIC: &[u8] = b"EOM-ITEM ";
const MAX_HEADER: usize = 64 * 1024;
/// The largest manifest: the item's text and history.
pub const MAX_MANIFEST: u64 = 128 * 1024 * 1024;
/// The largest git bundle.
pub const MAX_BUNDLE: u64 = 4 * 1024 * 1024 * 1024;
const MAX_BLOBS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Part {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Header {
    format: u32,
    /// The eom that wrote the file.
    eom: String,
    manifest: Part,
    #[serde(default)]
    blobs: Vec<Part>,
}

/// What goes in the file as a blob.
pub enum Blob {
    Bytes(Vec<u8>),
    File(PathBuf),
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn part_of(blob: &Blob) -> Result<Part> {
    match blob {
        Blob::Bytes(b) => Ok(Part {
            size: b.len() as u64,
            sha256: hex(&Sha256::digest(b)),
        }),
        Blob::File(p) => {
            let mut f = File::open(p).with_context(|| format!("can't read {}", p.display()))?;
            let (size, sha256) = copy(&mut f, &mut std::io::sink())?;
            Ok(Part { size, sha256 })
        }
    }
}

/// Copies everything, answering how much there was and its hash.
fn copy(from: &mut dyn Read, to: &mut dyn Write) -> Result<(u64, String)> {
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut size = 0u64;
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        to.write_all(&buf[..n])?;
        size += n as u64;
    }
    Ok((size, hex(&hash.finalize())))
}

/// Writes the file at `path`, which must not exist yet, readable by this
/// account alone. Nothing is left behind when it fails. Answers its size.
pub fn write(path: &Path, manifest: &[u8], blobs: &[Blob]) -> Result<u64> {
    if manifest.len() as u64 > MAX_MANIFEST {
        bail!(
            "the item's history is {}, and an export may hold at most {}",
            size_text(manifest.len()),
            size_text(MAX_MANIFEST as usize)
        );
    }
    let header = Header {
        format: FORMAT,
        eom: crate::VERSION.to_string(),
        manifest: Part {
            size: manifest.len() as u64,
            sha256: hex(&Sha256::digest(manifest)),
        },
        blobs: blobs.iter().map(part_of).collect::<Result<_>>()?,
    };
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut out = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => bail!(
            "{} exists already, and an export never replaces a file; give another name",
            path.display()
        ),
        Err(e) => return Err(e).with_context(|| format!("can't write {}", path.display())),
    };
    let result = (|| -> Result<u64> {
        crate::paths::make_private(path, 0o600)
            .with_context(|| format!("can't set permissions on {}", path.display()))?;
        out.write_all(MAGIC)?;
        out.write_all(serde_json::to_string(&header)?.as_bytes())?;
        out.write_all(b"\n")?;
        out.write_all(manifest)?;
        for (blob, part) in blobs.iter().zip(&header.blobs) {
            let (_, sha) = match blob {
                Blob::Bytes(b) => copy(&mut b.as_slice(), &mut out)?,
                Blob::File(p) => copy(&mut File::open(p)?, &mut out)?,
            };
            if sha != part.sha256 {
                bail!("a part of the export changed while it was written; export again");
            }
        }
        out.sync_all()?;
        Ok(out.metadata()?.len())
    })();
    drop(out);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result.with_context(|| format!("can't write {}", path.display()))
}

/// An export file, its header read and its size checked.
pub struct Reader {
    file: BufReader<File>,
    /// Where the manifest starts.
    start: u64,
    header: Header,
}

impl Reader {
    pub fn open(path: &Path) -> Result<Reader> {
        let shown = path.display();
        let meta = std::fs::metadata(path)
            .with_context(|| format!("can't read the export file {shown}"))?;
        if !meta.is_file() {
            bail!("{shown} isn't a file");
        }
        let mut file = BufReader::new(
            File::open(path).with_context(|| format!("can't read the export file {shown}"))?,
        );
        let mut magic = [0u8; MAGIC.len()];
        if file.read_exact(&mut magic).is_err() || magic != MAGIC {
            bail!("{shown} isn't an EO Mini item export; `eom item export` makes them");
        }
        let mut line = Vec::new();
        loop {
            let mut b = [0u8; 1];
            if file.read(&mut b)? == 0 || line.len() > MAX_HEADER {
                bail!("{shown} is damaged: its first line can't be read. Copy or export it again");
            }
            if b[0] == b'\n' {
                break;
            }
            line.push(b[0]);
        }
        // The format first, on its own: a newer one may have another header.
        let v: serde_json::Value = serde_json::from_slice(&line).with_context(|| {
            format!("{shown} is damaged: its first line can't be read. Copy or export it again")
        })?;
        let format = v["format"].as_u64().unwrap_or(0);
        if format == 0 {
            bail!("{shown} is damaged: it doesn't say its format. Copy or export it again");
        }
        if format > u64::from(FORMAT) {
            bail!(
                "{shown} was written by a newer eom ({}, export format {format}), and this one ({}) reads up to format {FORMAT}. Nothing was imported. Update eom here (`eom self-update`, or build the newer source), then import it again",
                one_word(v["eom"].as_str().unwrap_or("unknown")),
                crate::VERSION
            );
        }
        let header: Header = serde_json::from_value(v).with_context(|| {
            format!("{shown} is damaged: its first line can't be read. Copy or export it again")
        })?;
        if header.manifest.size > MAX_MANIFEST || header.blobs.len() > MAX_BLOBS {
            bail!("{shown} says it holds more than an item export can, so it wasn't read");
        }
        let start = (MAGIC.len() + line.len() + 1) as u64;
        let expected = header
            .blobs
            .iter()
            .try_fold(start + header.manifest.size, |n, b| n.checked_add(b.size));
        if expected != Some(meta.len()) {
            bail!(
                "{shown} is cut short or damaged: it's {} bytes, not the {} its first line says. Copy or export it again",
                meta.len(),
                expected.unwrap_or(u64::MAX)
            );
        }
        Ok(Reader {
            file,
            start,
            header,
        })
    }

    /// The eom that wrote it.
    pub fn eom(&self) -> String {
        one_word(&self.header.eom)
    }

    pub fn blobs(&self) -> &[Part] {
        &self.header.blobs
    }

    pub fn manifest(&mut self) -> Result<Vec<u8>> {
        let part = self.header.manifest.clone();
        let mut out = Vec::new();
        self.take(self.start, &part, &mut out)?;
        Ok(out)
    }

    /// One blob's bytes, refused past `max`.
    pub fn blob(&mut self, index: usize, max: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.blob_to(index, max, &mut out)?;
        Ok(out)
    }

    pub fn blob_to(&mut self, index: usize, max: u64, to: &mut dyn Write) -> Result<()> {
        let Some(part) = self.header.blobs.get(index).cloned() else {
            bail!("the export file is damaged: it names a part it doesn't hold");
        };
        if part.size > max {
            bail!(
                "the export file holds a part of {}, over the {} it may be",
                size_text(part.size as usize),
                size_text(max as usize)
            );
        }
        let at = self.start
            + self.header.manifest.size
            + self.header.blobs[..index]
                .iter()
                .map(|b| b.size)
                .sum::<u64>();
        self.take(at, &part, to)
    }

    fn take(&mut self, at: u64, part: &Part, to: &mut dyn Write) -> Result<()> {
        self.file.seek(SeekFrom::Start(at))?;
        let (size, sha) = copy(&mut (&mut self.file).take(part.size), to)?;
        if size != part.size || sha != part.sha256 {
            bail!(
                "the export file is damaged: a part of it doesn't match its checksum. Copy or export it again"
            );
        }
        Ok(())
    }
}

/// A version from a file, safe to print.
fn one_word(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || ".-+_".contains(*c))
        .take(40)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.eom-item");
        write(
            &path,
            b"{\"x\":1}",
            &[Blob::Bytes(b"one".to_vec()), Blob::Bytes(b"three".to_vec())],
        )
        .unwrap();
        (dir, path)
    }

    #[test]
    fn a_file_reads_back_and_is_never_replaced() {
        let (_d, path) = written();
        let mut r = Reader::open(&path).unwrap();
        assert_eq!(r.manifest().unwrap(), b"{\"x\":1}");
        assert_eq!(r.blob(1, 10).unwrap(), b"three");
        assert_eq!(r.blob(0, 10).unwrap(), b"one");
        assert!(r.blob(1, 4).is_err(), "over its limit");
        assert!(r.blob(2, 10).is_err());
        let e = write(&path, b"{}", &[]).unwrap_err();
        assert!(format!("{e:#}").contains("never replaces"), "{e:#}");
    }

    #[test]
    fn damage_is_noticed() {
        let (_d, path) = written();
        let good = std::fs::read(&path).unwrap();
        // Cut short.
        std::fs::write(&path, &good[..good.len() - 1]).unwrap();
        let e = Reader::open(&path).err().unwrap();
        assert!(format!("{e:#}").contains("cut short"), "{e:#}");
        // One byte changed.
        let mut bad = good.clone();
        *bad.last_mut().unwrap() ^= 1;
        std::fs::write(&path, &bad).unwrap();
        let e = Reader::open(&path).unwrap().blob(1, 10).unwrap_err();
        assert!(format!("{e:#}").contains("checksum"), "{e:#}");
        // Something else entirely.
        std::fs::write(&path, b"PK\x03\x04 a zip file").unwrap();
        let e = Reader::open(&path).err().unwrap();
        assert!(format!("{e:#}").contains("isn't an EO Mini item"), "{e:#}");
    }

    #[test]
    fn a_newer_format_says_to_update() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.eom-item");
        std::fs::write(
            &path,
            "EOM-ITEM {\"format\":2,\"eom\":\"9.1.0\",\"parts\":\"new\"}\nrest",
        )
        .unwrap();
        let e = format!("{:#}", Reader::open(&path).err().unwrap());
        assert!(e.contains("newer eom (9.1.0"), "{e}");
        assert!(e.contains("Update eom here"), "{e}");
    }
}
