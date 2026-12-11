//! Bounded file and folder archives shared by cloud sync and direct transfer.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use walkdir::WalkDir;
use zip::{write::SimpleFileOptions, CompressionMethod, ZipArchive, ZipWriter};

pub(crate) const FILE_ARCHIVE_LIMIT: usize = 64 * 1024 * 1024;
const MAX_FILE_ENTRIES: usize = 256;
const MAX_DEPTH: usize = 24;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("original file unavailable")]
    Unavailable,
    #[error("file archive limit exceeded")]
    Limit,
    #[error("invalid or unsupported file archive path")]
    Invalid,
    #[error("file excluded by capture settings")]
    Excluded,
    #[error(transparent)]
    Io(#[from] anyhow::Error),
}

impl Error {
    fn internal(err: impl Into<anyhow::Error>) -> Self {
        Self::Io(err.into())
    }
}

type Result<T> = std::result::Result<T, Error>;

fn safe_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 255
        || name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|ch| ch.is_control() || "<>:\"/\\|?*".contains(ch))
    {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    !matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn portable_name(path: &Path) -> Result<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| safe_name(name))
        .map(str::to_owned)
        .ok_or(Error::Invalid)
}

struct ArchiveEntry {
    path: PathBuf,
    name: String,
    directory: bool,
}

/// Check paths and sizes without reading file contents. Packing rechecks the same paths.
pub(crate) fn check_files<'a>(paths: impl Iterator<Item = &'a Path>) -> Result<()> {
    archive_entries(paths).map(|_| ())
}

fn archive_entries<'a>(paths: impl Iterator<Item = &'a Path>) -> Result<Vec<ArchiveEntry>> {
    let mut entries = Vec::new();
    let mut names = HashSet::new();
    let mut bytes = 22_u64;
    for path in paths {
        if !path.is_absolute() {
            return Err(Error::Unavailable);
        }
        let root_name = portable_name(path)?;
        for result in WalkDir::new(path)
            .follow_links(false)
            .follow_root_links(false)
            .sort_by_file_name()
            .max_depth(MAX_DEPTH + 1)
        {
            let entry = result.map_err(|_| Error::Unavailable)?;
            let directory = entry.file_type().is_dir();
            if !directory && !entry.file_type().is_file() {
                return Err(Error::Invalid);
            }
            if entry.depth() >= MAX_DEPTH || entries.len() >= MAX_FILE_ENTRIES {
                return Err(Error::Limit);
            }
            let relative = entry.path().strip_prefix(path).map_err(Error::internal)?;
            let mut name = root_name.clone();
            for component in relative.components() {
                let part = component
                    .as_os_str()
                    .to_str()
                    .filter(|part| safe_name(part))
                    .ok_or(Error::Invalid)?;
                name.push('/');
                name.push_str(part);
            }
            if !names.insert(name.to_lowercase()) {
                return Err(Error::Invalid);
            }
            if directory {
                name.push('/');
            } else {
                let file = File::open(entry.path()).map_err(|_| Error::Unavailable)?;
                bytes = bytes.saturating_add(file.metadata().map_err(Error::internal)?.len());
            }
            // Stored ZIP local and central headers repeat the encoded entry name.
            bytes = bytes.saturating_add(76 + 2 * name.len() as u64);
            if bytes > FILE_ARCHIVE_LIMIT as u64 {
                return Err(Error::Limit);
            }
            entries.push(ArchiveEntry {
                path: entry.into_path(),
                name,
                directory,
            });
        }
    }
    if entries.is_empty() {
        return Err(Error::Unavailable);
    }
    Ok(entries)
}

/// 用无压缩 ZIP 保留相对目录和文件原字节，同时限制总量、条目数与目录深度。
pub(crate) fn pack_files<'a>(paths: impl Iterator<Item = &'a Path>) -> Result<Vec<u8>> {
    let entries = archive_entries(paths)?;
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let mut total = 0;
    for entry in entries {
        if entry.directory {
            zip.add_directory(entry.name, options)
                .map_err(Error::internal)?;
            continue;
        }
        let file = File::open(&entry.path).map_err(|_| Error::Unavailable)?;
        let remaining = (FILE_ARCHIVE_LIMIT as u64).saturating_sub(total);
        zip.start_file(entry.name, options)
            .map_err(Error::internal)?;
        total += io::copy(&mut file.take(remaining + 1), &mut zip).map_err(Error::internal)?;
        if total > FILE_ARCHIVE_LIMIT as u64 {
            return Err(Error::Limit);
        }
    }
    let bytes = zip.finish().map_err(Error::internal)?.into_inner();
    if bytes.len() > FILE_ARCHIVE_LIMIT {
        return Err(Error::Limit);
    }
    Ok(bytes)
}

/// 在私有临时目录逐个还原条目。输入目录名不用于访问接收目录之外的路径。
pub(crate) fn unpack_files(
    bytes: Vec<u8>,
    downloads: &Path,
    file_limit: Option<u64>,
    excluded_suffixes: &[String],
) -> Result<(TempDir, Vec<String>)> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| Error::Invalid)?;
    if zip.is_empty() || zip.len() > MAX_FILE_ENTRIES {
        return Err(Error::Invalid);
    }
    fs::create_dir_all(downloads).map_err(Error::internal)?;
    let staging = tempfile::Builder::new()
        .prefix("Transfer-")
        .tempdir_in(downloads)
        .map_err(Error::internal)?;
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut total = 0;
    let mut names = HashSet::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).map_err(|_| Error::Invalid)?;
        if entry.compression() != CompressionMethod::Stored || entry.is_symlink() {
            return Err(Error::Invalid);
        }
        let name = entry.name().map_err(|_| Error::Invalid)?;
        let name = name.trim_end_matches('/');
        let parts: Vec<_> = name.split('/').collect();
        if parts.len() > MAX_DEPTH
            || parts.iter().any(|part| !safe_name(part))
            || !names.insert(name.to_lowercase())
        {
            return Err(Error::Invalid);
        }
        let root = staging.path().join(parts[0]);
        if !roots.contains(&root) {
            roots.push(root);
        }
        let target = parts
            .iter()
            .fold(staging.path().to_path_buf(), |path, part| path.join(part));
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(Error::internal)?;
            continue;
        }
        if excluded_suffixes
            .iter()
            .any(|suffix| name.to_lowercase().ends_with(suffix))
        {
            return Err(Error::Excluded);
        }
        let remaining = (FILE_ARCHIVE_LIMIT as u64).saturating_sub(total);
        let limit = remaining.min(file_limit.unwrap_or(remaining));
        let size = entry.size();
        if size > limit {
            return Err(Error::Limit);
        }
        fs::create_dir_all(target.parent().ok_or(Error::Invalid)?).map_err(Error::internal)?;
        let mut output = File::create_new(&target).map_err(Error::internal)?;
        let written =
            io::copy(&mut entry.by_ref().take(size + 1), &mut output).map_err(Error::internal)?;
        if written != size {
            return Err(Error::Invalid);
        }
        total += written;
    }
    Ok((
        staging,
        roots
            .into_iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn file_transfer_preserves_originals_and_empty_folders() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("original");
        fs::create_dir_all(source.join("empty")).unwrap();
        fs::write(source.join("sample.txt"), b"device sample").unwrap();
        let packed = pack_files(std::iter::once(source.as_path())).unwrap();
        // The returned temporary directory owns the paths until persistence is completed.
        let (staging, paths) = unpack_files(packed, temp.path(), Some(128), &[]).unwrap();
        assert!(Path::new(&paths[0]).join("empty").is_dir());
        assert_eq!(
            fs::read(Path::new(&paths[0]).join("sample.txt")).unwrap(),
            b"device sample"
        );
        drop(staging);
        assert!(!Path::new(&paths[0]).exists());
    }

    #[test]
    fn file_transfer_rejects_escaping_and_over_limit_entries() {
        let temp = tempfile::tempdir().unwrap();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "../outside.txt",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(b"untrusted").unwrap();
        let data = zip.finish().unwrap().into_inner();
        assert!(unpack_files(data, temp.path(), None, &[]).is_err());
        assert!(!temp.path().join("outside.txt").exists());

        let sample = temp.path().join("sample.txt");
        fs::write(&sample, b"abcd").unwrap();
        let data = pack_files(std::iter::once(sample.as_path())).unwrap();
        assert!(matches!(
            unpack_files(data, temp.path(), Some(3), &[]),
            Err(Error::Limit)
        ));
    }
}
