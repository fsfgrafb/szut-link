//! Shared Wintun cache for the two single-file Windows clients.
use anyhow::{Context, Result, ensure};
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath},
};

const DLL: &[u8] = include_bytes!(env!("SZUT_WINTUN_DLL"));

// Ask Windows for the machine directory, never trust a user-supplied environment path.
fn cache_dir() -> Result<PathBuf> {
    let mut path = null_mut();
    // SAFETY: the Shell returns a NUL-terminated wide string owned by the COM allocator.
    unsafe {
        let hr = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, null_mut(), &mut path);
        if hr < 0 || path.is_null() {
            CoTaskMemFree(path.cast());
            anyhow::bail!("cannot locate Program Files ({hr:#x})");
        }
        let mut len = 0;
        while *path.add(len) != 0 {
            len += 1;
        }
        let root = OsString::from_wide(std::slice::from_raw_parts(path, len));
        CoTaskMemFree(path.cast());
        let dir = PathBuf::from(root).join("SZUT Link");
        ensure!(dir.is_absolute(), "invalid Program Files path");
        Ok(dir)
    }
}

// Pin both entries against rename/delete through LoadLibraryExW and reject junctions.
// Windows needs write sharing on the directory to rename a child into it.
// The DLL itself permits only other readers.
fn lock(path: &Path, directory: bool) -> io::Result<File> {
    let share = if directory {
        FILE_SHARE_READ | FILE_SHARE_WRITE
    } else {
        FILE_SHARE_READ
    };
    let file = File::options()
        .read(true)
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.is_dir() != directory || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("unexpected Wintun cache entry"));
    }
    Ok(file)
}

fn verified(path: &Path) -> io::Result<Option<File>> {
    let mut file = match lock(path, false) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if file.metadata()?.len() != DLL.len() as u64 {
        return Ok(None);
    }
    let mut bytes = vec![0; DLL.len()];
    file.read_exact(&mut bytes)?;
    Ok((bytes == DLL).then_some(file))
}

fn prepare(path: &Path) -> Result<File> {
    if let Some(file) = verified(path).context("verify existing DLL")? {
        return Ok(file);
    }
    // Publish atomically. Never open the destination for writing (it could be a hard link).
    let id = getrandom::u64().map_err(|_| io::Error::other("cannot name temporary DLL"))?;
    let tmp = path.with_extension(format!("{id:016x}.tmp"));
    let mut out = File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&tmp)
        .context("create temporary DLL")?;
    let written = out.write_all(DLL);
    drop(out);
    let published = written.and_then(|()| fs::rename(&tmp, path));
    if published.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    // A concurrent client may already have published and locked the same DLL.
    if let Some(file) = verified(path).context("verify installed DLL")? {
        return Ok(file);
    }
    published.context("publish Wintun DLL")?;
    anyhow::bail!("Wintun cache verification failed")
}

pub(super) fn load() -> Result<wintun::Wintun> {
    let dir = cache_dir()?;
    match fs::create_dir(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            return Err(e).context("create Wintun cache (administrator required)");
        }
        _ => {}
    }
    let _directory = lock(&dir, true)?;
    let path = dir.join("wintun.dll");
    let _file = prepare(&path)?;
    // SAFETY: the absolute path is locked and matches the bundled official DLL.
    // Restrict the DLL's imports to the Windows system directory.
    unsafe {
        let library = Library::load_with_flags(&path, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
        Ok(wintun::load_from_library(library)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_reuses_locked_bytes_and_repairs_corruption() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("SZUT 测试 {:x}", getrandom::u64().unwrap()));
        fs::create_dir(&dir)?;
        let directory = lock(&dir, true)?;
        let path = dir.join("wintun.dll");
        let first = prepare(&path).context("first use")?;
        assert_eq!(fs::read(&path)?, DLL);
        assert!(fs::remove_file(&path).is_err());
        assert!(File::options().write(true).open(&path).is_err());
        drop(prepare(&path).context("reuse")?);
        drop(first);

        // If the test filesystem permits hard links, verify that repair leaves
        // other names of the damaged file intact.
        let mut damaged = DLL.to_vec();
        damaged[0] ^= 1;
        fs::write(&path, &damaged).context("damage cache")?;
        let other = dir.join("other");
        let linked = match fs::hard_link(&path, &other) {
            Ok(()) => true,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
                ) =>
            {
                false
            }
            Err(e) => return Err(e.into()),
        };
        assert!(verified(&path)?.is_none());
        drop(prepare(&path).context("repair")?);
        assert_eq!(fs::read(&path)?, DLL);
        if linked {
            assert_eq!(fs::read(&other)?, damaged);
            fs::remove_file(other)?;
        }
        fs::remove_file(&path).context("remove cached DLL")?;
        drop(directory);
        fs::remove_dir(dir)?;
        Ok(())
    }
}
