use std::fs::{self, DirBuilder};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

pub(super) type Stream = UnixStream;

pub(super) struct Endpoint {
    path: PathBuf,
    uid: u32,
}

impl Endpoint {
    pub(super) fn new(project: &str) -> io::Result<Self> {
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        // Project paths (and TMPDIR on macOS) can exceed sockaddr_un's limit.
        let path = PathBuf::from(format!("/tmp/flux-test-{uid}")).join(project);
        Ok(Self { path, uid })
    }

    fn private_dir(&self, create: bool) -> io::Result<()> {
        let dir = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        if create {
            match DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.uid() != self.uid || meta.mode() & 0o777 != 0o700 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "untrusted compiler socket directory",
            ));
        }
        Ok(())
    }

    fn socket_exists(&self) -> io::Result<()> {
        self.private_dir(false)?;
        let meta = fs::symlink_metadata(&self.path)?;
        if !meta.file_type().is_socket() || meta.uid() != self.uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "untrusted compiler socket",
            ));
        }
        Ok(())
    }

    pub(super) fn connect(&self) -> io::Result<Stream> {
        self.socket_exists()?;
        // Use a nonblocking connect even when the listener's backlog is full.
        // SAFETY: zero is a valid initial value and pathname bytes include trailing NUL space.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as _;
        let path = self.path.as_os_str().as_bytes();
        if path.len() >= address.sun_path.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for (dest, value) in address.sun_path.iter_mut().zip(path) {
            *dest = *value as _;
        }
        let length =
            (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1) as libc::socklen_t;
        #[cfg(target_os = "macos")]
        {
            address.sun_len = length as u8;
        }
        // SAFETY: this opens an AF_UNIX stream and transfers sole ownership of its descriptor.
        let socket = unsafe {
            #[cfg(target_os = "linux")]
            let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
            #[cfg(not(target_os = "linux"))]
            let kind = libc::SOCK_STREAM;
            let fd = libc::socket(libc::AF_UNIX, kind, 0);
            if fd == -1 {
                return Err(io::Error::last_os_error());
            }
            UnixStream::from_raw_fd(fd)
        };
        // SAFETY: the socket is live, and address is initialized for length bytes.
        unsafe {
            let fd = socket.as_raw_fd();
            #[cfg(not(target_os = "linux"))]
            if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                return Err(io::Error::last_os_error());
            }
            socket.set_nonblocking(true)?;
            if libc::connect(fd, (&raw const address).cast(), length) == -1 {
                return Err(io::Error::last_os_error());
            }
            #[cfg(target_os = "macos")]
            {
                let one = 1_i32;
                if libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_NOSIGPIPE,
                    (&raw const one).cast(),
                    size_of::<i32>() as _,
                ) == -1
                {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        Ok(socket)
    }

    pub(super) fn listen(&self) -> io::Result<Listener> {
        self.private_dir(true)?;
        let listener = UnixListener::bind(&self.path)?;
        if let Err(error) = listener.set_nonblocking(true) {
            let _ = self.remove();
            return Err(error);
        }
        Ok(Listener(listener))
    }

    // Call only under the project owner lock (or while retiring its owner).
    pub(super) fn remove(&self) -> io::Result<()> {
        match self.socket_exists() {
            Ok(()) => fs::remove_file(&self.path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

pub(super) struct Listener(UnixListener);

impl Listener {
    pub(super) fn accept(&mut self) -> io::Result<Option<Stream>> {
        match self.0.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(true)?;
                Ok(Some(stream))
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error),
        }
    }
}
