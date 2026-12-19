//! The notes folder on this device. Names are file names inside it
//! (`Groceries.md`); only top-level, non-hidden `.md` files take part in sync.
//! Android's Storage Access Framework will implement this trait too.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::Result;

#[derive(Debug, Clone, PartialEq)]
pub struct LocalEntry {
    pub name: String,
    pub size: u64,
    /// Milliseconds since the epoch.
    pub mtime: i64,
}

pub trait LocalStore {
    fn list(&self) -> Result<Vec<LocalEntry>>;
    fn read(&self, name: &str) -> Result<Vec<u8>>;
    /// Writes a file in one step (no half-written file is ever visible).
    fn write(&self, name: &str, data: &[u8]) -> Result<LocalEntry>;
    /// Moves a file into the folder's `.trash`, as deleting a note in the apps does.
    fn trash(&self, name: &str) -> Result<()>;
    fn exists(&self, name: &str) -> bool;
    fn stat(&self, name: &str) -> Option<LocalEntry>;
}

/// True for names the sync looks at.
pub fn is_synced_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains('/') && !name.contains('\\') && name.ends_with(".md")
}

pub struct FsStore {
    pub dir: PathBuf,
}

impl FsStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        FsStore { dir: dir.into() }
    }
}

fn ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// `name.md`, or `name 2.md`, `name 3.md`... whichever is free in `dir`
/// (the same scheme the desktop app uses).
pub fn unique_name(dir: &std::path::Path, stem: &str) -> String {
    let first = format!("{stem}.md");
    if !dir.join(&first).exists() {
        return first;
    }
    (2..).map(|i| format!("{stem} {i}.md")).find(|n| !dir.join(n).exists()).unwrap()
}

impl LocalStore for FsStore {
    fn list(&self) -> Result<Vec<LocalEntry>> {
        let rd = match fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut out = Vec::new();
        for e in rd {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !is_synced_name(&name) {
                continue;
            }
            let md = e.metadata()?;
            if !md.is_file() {
                continue;
            }
            out.push(LocalEntry { name, size: md.len(), mtime: md.modified().map(ms).unwrap_or(0) });
        }
        Ok(out)
    }

    fn read(&self, name: &str) -> Result<Vec<u8>> {
        Ok(fs::read(self.dir.join(name))?)
    }

    fn write(&self, name: &str, data: &[u8]) -> Result<LocalEntry> {
        fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(".{name}.sync-tmp"));
        fs::write(&tmp, data)?;
        let dest = self.dir.join(name);
        fs::rename(&tmp, &dest)?;
        let md = fs::metadata(&dest)?;
        Ok(LocalEntry { name: name.to_string(), size: md.len(), mtime: md.modified().map(ms).unwrap_or(0) })
    }

    fn trash(&self, name: &str) -> Result<()> {
        let src = self.dir.join(name);
        if !src.exists() {
            return Ok(());
        }
        let tdir = self.dir.join(".trash");
        fs::create_dir_all(&tdir)?;
        let stem = name.strip_suffix(".md").unwrap_or(name);
        let dest = tdir.join(unique_name(&tdir, stem));
        fs::rename(&src, &dest)?;
        // The file time records when it was trashed, as in the apps.
        if let Ok(f) = fs::File::options().write(true).open(&dest) {
            let _ = f.set_modified(SystemTime::now());
        }
        Ok(())
    }

    fn exists(&self, name: &str) -> bool {
        self.dir.join(name).exists()
    }

    fn stat(&self, name: &str) -> Option<LocalEntry> {
        let md = fs::metadata(self.dir.join(name)).ok()?;
        md.is_file().then(|| LocalEntry { name: name.to_string(), size: md.len(), mtime: md.modified().map(ms).unwrap_or(0) })
    }
}
