use browser_chat_protocol::{EXTENSION_ORIGIN, HOST_NAME, home, socket_path};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use tokio::net::UnixListener;

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

pub fn uid() -> u32 {
    // SAFETY: geteuid takes no arguments and has no memory preconditions.
    unsafe { libc::geteuid() }
}

pub struct LocalSocket {
    pub listener: UnixListener,
    path: PathBuf,
    _lock: File,
}

impl LocalSocket {
    pub fn bind() -> io::Result<Self> {
        Self::bind_at(socket_path()?)
    }

    fn bind_at(path: PathBuf) -> io::Result<Self> {
        let directory = path
            .parent()
            .ok_or_else(|| denied("invalid socket directory"))?;
        match fs::DirBuilder::new().mode(0o700).create(directory) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let meta = fs::symlink_metadata(directory)?;
        if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o777 != 0o700 {
            return Err(denied(
                "socket directory must be owned by this user with mode 0700",
            ));
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(directory.join("service.lock"))?;
        let meta = lock.metadata()?;
        if !meta.is_file() || meta.uid() != uid() || meta.mode() & 0o777 != 0o600 {
            return Err(denied("invalid service lock file"));
        }
        lock.try_lock().map_err(|e| {
            io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("could not lock service: {e}"),
            )
        })?;
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_socket() && meta.uid() == uid() => {
                match std::os::unix::net::UnixStream::connect(&path) {
                    Ok(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::AddrInUse,
                            "socket is already in use",
                        ));
                    }
                    Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                        fs::remove_file(&path)?
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(_) => return Err(denied("refusing to replace socket path")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let socket = Self {
            listener: UnixListener::bind(&path)?,
            path,
            _lock: lock,
        };
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600))?;
        Ok(socket)
    }
}

impl Drop for LocalSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Deserialize, Serialize)]
struct NativeManifest {
    name: String,
    description: String,
    path: PathBuf,
    #[serde(rename = "type")]
    kind: String,
    allowed_origins: Vec<String>,
}

fn manifest_path() -> io::Result<PathBuf> {
    Ok(home()?
        .join("Library/Application Support/Google/Chrome/NativeMessagingHosts")
        .join(format!("{HOST_NAME}.json")))
}

fn owned_manifest(path: &Path) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !meta.is_file() || meta.uid() != uid() || meta.len() > 16_384 {
        return Err(denied("refusing to replace existing native host manifest"));
    }
    let current: NativeManifest = serde_json::from_slice(&fs::read(path)?)?;
    if current.name != HOST_NAME
        || current.kind != "stdio"
        || current.allowed_origins != [EXTENSION_ORIGIN]
    {
        return Err(denied("refusing to replace unrelated native host manifest"));
    }
    Ok(true)
}

fn install(path: &Path, executable: PathBuf) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| denied("invalid manifest directory"))?;
    fs::create_dir_all(directory)?;
    let replace = owned_manifest(path)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer_pretty(
        &mut file,
        &NativeManifest {
            name: HOST_NAME.into(),
            description: "Browser Chat Side Panel local browser bridge".into(),
            path: executable,
            kind: "stdio".into(),
            allowed_origins: vec![EXTENSION_ORIGIN.into()],
        },
    )?;
    writeln!(file)?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}

fn uninstall(path: &Path) -> io::Result<()> {
    if owned_manifest(path)? {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn configure_native_host(enable: bool) -> io::Result<()> {
    let path = manifest_path()?;
    if enable {
        install(&path, fs::canonicalize(std::env::current_exe()?)?)?;
        eprintln!("Installed {}", path.display());
    } else {
        uninstall(&path)?;
        eprintln!("Removed {} (if installed)", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, net::UnixListener as StdListener};

    #[tokio::test]
    async fn socket_permissions_lock_and_stale_cleanup() {
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        let directory = tmp.path().join("run");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .unwrap();
        let path = directory.join("run.sock");
        drop(StdListener::bind(&path).unwrap());
        let socket = LocalSocket::bind_at(path.clone()).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert!(LocalSocket::bind_at(path.clone()).is_err());
        drop(socket);
        assert!(!path.exists());
        fs::write(&path, "keep").unwrap();
        assert!(LocalSocket::bind_at(path.clone()).is_err());
        fs::remove_file(&path).unwrap();
        symlink(directory.join("missing"), &path).unwrap();
        assert!(LocalSocket::bind_at(path.clone()).is_err());
        assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    }

    #[test]
    fn manifest_install_upgrade_and_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("native/host.json");
        let exe = PathBuf::from("/example/browser-chatd");
        install(&path, exe.clone()).unwrap();
        let value: NativeManifest = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(value.path, exe);
        assert_eq!(value.allowed_origins, [EXTENSION_ORIGIN]);
        install(&path, exe.clone()).unwrap();
        uninstall(&path).unwrap();
        uninstall(&path).unwrap();
        fs::write(&path, "{}").unwrap();
        assert!(install(&path, exe).is_err());
        assert!(uninstall(&path).is_err());
    }
}
