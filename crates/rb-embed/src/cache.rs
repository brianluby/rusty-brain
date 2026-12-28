//! Passive pin inspection, independent of the inference runtime.
use std::path::Path;
/// One file of a pinned model revision and its SHA-256 (lowercase hex).
#[derive(Debug, Clone, Copy)]
pub struct PinnedFile {
    pub name: &'static str,
    pub sha256: &'static str,
}

/// Static evidence for the pinned files here, not runtime or tokenizer health.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachedPin {
    Verified,
    Missing,
    Corrupt,
    Unknown,
}

pub(crate) fn inspect_pin(
    root: &Path,
    repo: &str,
    revision: &str,
    files: &[PinnedFile],
    budget: u64,
) -> CachedPin {
    #[cfg(unix)]
    match unix::snapshot(root, repo, revision, files, budget) {
        Ok(status) => status,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => CachedPin::Missing,
        Err(_) => CachedPin::Unknown,
    }
    #[cfg(not(unix))]
    {
        let _ = (root, repo, revision, files, budget);
        CachedPin::Unknown
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        ffi::{CString, OsStr},
        fs::File,
        io::{self, ErrorKind, Read},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::ffi::OsStrExt,
        },
        path::Component,
    };

    // Open one component per descriptor, including the configured cache root.
    fn child(parent: &File, name: &OsStr, dir: bool) -> io::Result<File> {
        let name = CString::new(name.as_bytes())?;
        let mut flags =
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_NOCTTY;
        if dir {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: parent and NUL-terminated component live through openat; no creation flags.
        #[allow(unsafe_code)]
        let file = unsafe {
            let fd = libc::openat(parent.as_raw_fd(), name.as_ptr(), flags);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            File::from_raw_fd(fd)
        };
        if !dir && !file.metadata()?.is_file() {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(file)
    }

    fn directory(root: &Path) -> io::Result<File> {
        let mut parent = File::open(if root.is_absolute() { "/" } else { "." })?;
        for c in root.components() {
            match c {
                Component::Normal(n) => parent = child(&parent, n, true)?,
                Component::RootDir | Component::CurDir => (),
                _ => return Err(ErrorKind::InvalidInput.into()),
            }
        }
        Ok(parent)
    }

    fn nofollow_symlink(error: &io::Error) -> bool {
        // FreeBSD reports EMLINK rather than ELOOP for O_NOFOLLOW.
        matches!(error.raw_os_error(), Some(libc::ELOOP | libc::EMLINK))
    }

    fn member(repo: &File, path: &Path, snapshot: &File, name: &str) -> io::Result<File> {
        match child(snapshot, name.as_ref(), false) {
            Err(e) if nofollow_symlink(&e) => (),
            result => return result,
        }
        // Read the link itself, never open through it. Only a direct child of blobs is valid.
        let name = CString::new(name)?;
        let mut buf = [0u8; 4096];
        // SAFETY: both the directory and name remain valid; buf has exactly the supplied capacity.
        #[allow(unsafe_code)]
        let n = unsafe {
            libc::readlinkat(
                snapshot.as_raw_fd(),
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if n < 0 || n as usize == buf.len() {
            return Err(ErrorKind::InvalidData.into());
        }
        let link = Path::new(OsStr::from_bytes(&buf[..n as usize]));
        let blob = link.file_name().ok_or(ErrorKind::InvalidData)?;
        if link != Path::new("../../blobs").join(blob)
            && !(link.is_absolute() && link == path.join("blobs").join(blob))
        {
            return Err(ErrorKind::InvalidData.into());
        }
        let blobs = child(repo, "blobs".as_ref(), true).map_err(|_| ErrorKind::InvalidData)?;
        child(&blobs, blob, false).map_err(|_| ErrorKind::InvalidData.into())
    }

    #[test]
    fn cached_pin_recognizes_both_no_follow_errors_but_not_missing_or_denied_files() {
        for code in [libc::ELOOP, libc::EMLINK] {
            assert!(nofollow_symlink(&io::Error::from_raw_os_error(code)));
        }
        for code in [libc::ENOENT, libc::EACCES] {
            assert!(!nofollow_symlink(&io::Error::from_raw_os_error(code)));
        }
    }

    #[test]
    fn cached_pin_parent_swap_cannot_redirect_a_member_open() {
        use std::{fs, os::unix::fs::symlink};
        let tmp = std::env::temp_dir().join(format!("rb-swap-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let path = tmp.canonicalize().unwrap().join("snapshot");
        let other = tmp.join("other");
        fs::create_dir(&path).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(path.join("model"), b"original").unwrap();
        fs::write(other.join("model"), b"redirected").unwrap();
        let pinned = directory(&path).unwrap();
        fs::rename(&path, tmp.join("old")).unwrap();
        symlink(&other, &path).unwrap();
        assert!(directory(&path).is_err());
        let mut data = String::new();
        child(&pinned, "model".as_ref(), false)
            .unwrap()
            .read_to_string(&mut data)
            .unwrap();
        assert_eq!(data, "original");
        fs::remove_dir_all(tmp).unwrap();
    }

    pub(super) fn snapshot(
        root: &Path,
        repo: &str,
        revision: &str,
        files: &[PinnedFile],
        mut budget: u64,
    ) -> io::Result<CachedPin> {
        let folder = format!("models--{}", repo.replace('/', "--"));
        let repo = child(&directory(root)?, folder.as_ref(), true)?;
        let refs = child(&repo, "refs".as_ref(), true)?;
        let reference = child(&refs, revision.as_ref(), false)?;
        let mut value = String::new();
        reference.take(65).read_to_string(&mut value)?;
        if value.len() > 64 || value.trim_end() != revision {
            return Ok(CachedPin::Unknown);
        }
        let snapshots = child(&repo, "snapshots".as_ref(), true)?;
        let snapshot = child(&snapshots, revision.as_ref(), true)?;
        let path = root.join(folder);
        let mut status = CachedPin::Verified;
        let mut buf = [0; 16384];
        for file in files {
            let source = match member(&repo, &path, &snapshot, file.name) {
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    if status == CachedPin::Verified {
                        status = CachedPin::Missing;
                    }
                    continue;
                }
                result => result?,
            };
            let meta = source.metadata()?;
            if meta.len() > budget {
                return Ok(CachedPin::Unknown);
            }
            budget -= meta.len();
            let mut input = source.take(meta.len() + 1);
            let mut hash = Sha256::new();
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
            }
            if input.limit() != 1 || input.get_ref().metadata()?.modified()? != meta.modified()? {
                return Ok(CachedPin::Unknown);
            }
            if format!("{:x}", hash.finalize()) != file.sha256 {
                status = CachedPin::Corrupt;
            }
        }
        Ok(status)
    }
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    #[cfg(unix)]
    fn cached_pin_checks_only_bounded_snapshot_files_and_contained_blobs() {
        use std::{fs, os::unix::fs::symlink};
        let tmp = std::env::temp_dir().join(format!("rb-pin-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();

        let root = tmp.canonicalize().unwrap().join("cache");
        let files = ["config", "tokens", "tokenizer", "special", "model"].map(|name| PinnedFile {
            name,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        });
        let probe = || inspect_pin(&root, "org/model", "revision", &files, 15);
        assert_eq!(probe(), CachedPin::Missing);
        assert!(!root.exists());
        let repo = root.join("models--org--model");
        let snapshot = repo.join("snapshots").join("revision");
        fs::create_dir_all(&snapshot).unwrap();
        fs::create_dir(repo.join("blobs")).unwrap();
        fs::create_dir(repo.join("refs")).unwrap();
        fs::write(repo.join("refs").join("revision"), "revision").unwrap();
        for file in &files[..4] {
            fs::write(snapshot.join(file.name), b"abc").unwrap();
        }
        assert_eq!(probe(), CachedPin::Missing);
        let model = snapshot.join("model");
        fs::write(&model, b"abc").unwrap();
        assert_eq!(probe(), CachedPin::Verified);
        fs::write(&model, b"bad").unwrap();
        assert_eq!(probe(), CachedPin::Corrupt);
        fs::write(&model, b"abcd").unwrap();
        assert_eq!(probe(), CachedPin::Unknown);
        fs::remove_file(&model).unwrap();
        let blob = repo.join("blobs/data");
        fs::write(&blob, b"abc").unwrap();
        fs::write(tmp.join("outside"), b"abc").unwrap();
        symlink(tmp.join("outside"), &model).unwrap();
        assert_eq!(probe(), CachedPin::Unknown);
        fs::remove_file(&model).unwrap();
        symlink("../../blobs/data", &model).unwrap();
        assert_eq!(probe(), CachedPin::Verified);
        fs::remove_file(&blob).unwrap();
        assert_eq!(probe(), CachedPin::Unknown);
        symlink(tmp.join("outside"), &blob).unwrap();
        assert_eq!(probe(), CachedPin::Unknown);
        fs::remove_file(&blob).unwrap();
        fs::create_dir(&blob).unwrap();
        assert_eq!(probe(), CachedPin::Unknown);
        fs::remove_dir(&blob).unwrap();
        fs::write(&blob, b"abc").unwrap();
        let reference = repo.join("refs/revision");
        fs::rename(&reference, tmp.join("ref")).unwrap();
        symlink(tmp.join("ref"), &reference).unwrap();
        assert_eq!(probe(), CachedPin::Unknown);
        fs::remove_file(&reference).unwrap();
        fs::rename(tmp.join("ref"), &reference).unwrap();
        for path in [&reference, &blob, &model] {
            let saved = tmp.join("saved");
            fs::rename(path, &saved).unwrap();
            let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: the path stays NUL-terminated throughout mkfifo.
            #[allow(unsafe_code)]
            let result = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
            assert_eq!(result, 0);
            assert_eq!(probe(), CachedPin::Unknown);
            fs::remove_file(path).unwrap();
            fs::rename(saved, path).unwrap();
        }
        fs::rename(&root, tmp.join("saved")).unwrap();
        symlink(tmp.join("saved"), &root).unwrap();
        assert_eq!(probe(), CachedPin::Unknown);
        fs::remove_dir_all(tmp).unwrap();
    }
}
