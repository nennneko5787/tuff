//! Whole NBT files on disk, written the way vanilla replaces them.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use tuff_nbt::{Compound, Compression, NamedTag, NbtLimits, Tag};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Upper bound on any decompressed NBT file read from the world (level.dat,
/// saved data, player data). Generous enough for heavily used player files.
pub const MAX_FILE_NBT_BYTES: usize = 32 * 1024 * 1024;

/// Makes a file creation, rename or removal in `dir` durable.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn temp_path(dir: &Path, name: &str) -> std::path::PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{name}.{}.{}.tmp", std::process::id(), seq))
}

fn write_durable(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

pub(crate) fn replace_rename(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
            ) =>
        {
            match fs::remove_file(to) {
                Ok(()) => {}
                Err(remove) if remove.kind() == io::ErrorKind::NotFound => {}
                Err(remove) => return Err(remove),
            }
            fs::rename(from, to)
        }
        Err(err) => Err(err),
    }
}

/// Replaces `target` with `contents` without keeping a backup: the new bytes
/// are synced to a temporary file and renamed into place, then the directory
/// is synced. Used for extra files (data packs, icons) that are not whole
/// NBT document records.
pub fn atomic_replace(target: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = target.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let temp = temp_path(dir, name);
    let result = (|| {
        write_durable(&temp, contents)?;
        replace_rename(&temp, target)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Replaces `target` the way vanilla's `Util.safeReplaceFile` does: the new
/// contents go to a temporary file first, the previous file is kept as
/// `<target>_old`, and the temporary file is renamed into place.
///
/// The previous file is hard-linked into the backup when the filesystem
/// supports it, so large documents are not copied; otherwise it is copied
/// and synced. The directory is synced after the renames.
pub fn safe_replace(target: &Path, contents: &[u8]) -> io::Result<()> {
    let dir = target.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data");
    let temp = temp_path(dir, name);
    let backup = dir.join(format!("{name}_old"));
    let backup_temp = temp_path(dir, &format!("{name}_old"));
    let mut backup_temp_exists = false;
    let result = (|| {
        write_durable(&temp, contents)?;
        if target.exists() {
            if fs::hard_link(target, &backup_temp).is_err() {
                fs::copy(target, &backup_temp)?;
                File::open(&backup_temp)?.sync_all()?;
            }
            backup_temp_exists = true;
            replace_rename(&backup_temp, &backup)?;
            backup_temp_exists = false;
        }
        replace_rename(&temp, target)?;
        sync_dir(dir)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
        if backup_temp_exists {
            let _ = fs::remove_file(&backup_temp);
        }
    }
    result
}

/// Reads a gzip-compressed NBT file's root compound. A missing file is `None`.
pub fn read_nbt_file(path: &Path) -> io::Result<Option<Compound>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let limits = NbtLimits {
        max_bytes: MAX_FILE_NBT_BYTES,
        ..NbtLimits::TRUSTED
    };
    let (named, _) = NamedTag::from_bytes(&data, limits).map_err(io::Error::other)?;
    match named.tag {
        Tag::Compound(root) => Ok(Some(root)),
        _ => Err(io::Error::other(format!(
            "{} does not contain a compound",
            path.display()
        ))),
    }
}

/// Writes `root` as a gzip-compressed, unnamed-root NBT file via
/// [`safe_replace`].
pub fn write_nbt_file(path: &Path, root: Compound) -> io::Result<()> {
    let raw = NamedTag::new("", root)
        .to_bytes(Compression::None)
        .map_err(io::Error::other)?;
    if raw.len() > MAX_FILE_NBT_BYTES {
        return Err(io::Error::other(format!(
            "{} is {} bytes, over the {MAX_FILE_NBT_BYTES} byte read limit",
            path.display(),
            raw.len()
        )));
    }
    let bytes = Compression::Gzip.compress(raw).map_err(io::Error::other)?;
    safe_replace(path, &bytes)
}

const MAX_FILE_NAME: usize = 255;
const ILLEGAL_FILE_CHARACTERS: [char; 15] = [
    '/', '\n', '\r', '\t', '\0', '\u{c}', '`', '?', '*', '\\', '<', '>', '|', '"', ':',
];

/// Replaces characters that are illegal in file names on some platform.
pub fn sanitize_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if ILLEGAL_FILE_CHARACTERS.contains(&c) || matches!(c, '.' | '"') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Whether a name avoids Windows reserved device names and a trailing dot.
pub fn is_path_part_portable(name: &str) -> bool {
    if name.ends_with('.') {
        return false;
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "COM" | "CLOCK$" | "CON" | "PRN" | "AUX" | "NUL"
    ) || ((stem.len() == 4)
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    !reserved
}

fn truncate_chars(text: &str, max: usize) -> &str {
    text.char_indices()
        .nth(max)
        .map_or(text, |(index, _)| &text[..index])
}

fn split_copy_counter(name: &str) -> Option<(&str, u32)> {
    let inner = name.strip_suffix(')')?;
    let open = inner.rfind(" (")?;
    let digits = &inner[open + 2..];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((&inner[..open], digits.parse().ok()?))
}

/// Picks a directory name under `base_dir` that does not exist yet, as
/// `name`, `name (1)`, `name (2)` and so on, followed by `suffix`.
pub fn find_available_name(base_dir: &Path, name: &str, suffix: &str) -> io::Result<String> {
    let mut base = sanitize_name(name);
    if !is_path_part_portable(&base) {
        base = format!("_{base}_");
    }
    let mut count = 0u32;
    if let Some((stem, parsed)) = split_copy_counter(&base) {
        count = parsed;
        base = stem.to_owned();
    }
    let room = MAX_FILE_NAME.saturating_sub(suffix.chars().count());
    base = truncate_chars(&base, room).to_owned();
    loop {
        let candidate = if count == 0 {
            base.clone()
        } else {
            let tail = format!(" ({count})");
            let room = MAX_FILE_NAME - tail.len();
            format!("{}{tail}", truncate_chars(&base, room))
        };
        let full = format!("{candidate}{suffix}");
        if !base_dir.join(&full).exists() {
            return Ok(full);
        }
        count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[tuff_core::watchdog]
    #[test]
    fn safe_replace_keeps_the_previous_version_and_no_temporary_files() {
        let dir = TestDir::new();
        let target = dir.path().join("level.dat");
        safe_replace(&target, b"one").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"one");
        safe_replace(&target, b"two").unwrap();
        safe_replace(&target, b"three").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"three");
        assert_eq!(fs::read(dir.path().join("level.dat_old")).unwrap(), b"two");
        assert_eq!(names(dir.path()), ["level.dat", "level.dat_old"]);
    }

    #[tuff_core::watchdog]
    #[test]
    fn atomic_replace_replaces_files_without_a_backup() {
        let dir = TestDir::new();
        let target = dir.path().join("datapacks").join("pack.zip");
        atomic_replace(&target, b"first").unwrap();
        atomic_replace(&target, b"second").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"second");
        assert_eq!(names(target.parent().unwrap()), ["pack.zip"]);
        assert!(!dir.path().join("datapacks").join("pack.zip_old").exists());
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[tuff_core::watchdog]
    #[test]
    fn available_names_count_up_past_existing_directories() {
        let dir = crate::test_dir::TestDir::new();
        let root = dir.path();
        assert_eq!(
            find_available_name(root, "My World", "").unwrap(),
            "My World"
        );
        fs::create_dir(root.join("My World")).unwrap();
        assert_eq!(
            find_available_name(root, "My World", "").unwrap(),
            "My World (1)"
        );
        fs::create_dir(root.join("My World (1)")).unwrap();
        assert_eq!(
            find_available_name(root, "My World (1)", "").unwrap(),
            "My World (2)"
        );
    }

    #[tuff_core::watchdog]
    #[test]
    fn names_are_sanitised_portable_and_bounded() {
        let dir = crate::test_dir::TestDir::new();
        let root = dir.path();
        assert_eq!(find_available_name(root, "a/b:c.d", "").unwrap(), "a_b_c_d");
        assert_eq!(find_available_name(root, "CON", "").unwrap(), "_CON_");
        let long = "x".repeat(400);
        assert_eq!(find_available_name(root, &long, ".zip").unwrap().len(), 255);
    }
}
