use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::ExitStatusExt;
use std::path::{Component, Path, Prefix};
use std::process::ExitStatus;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_INSUFFICIENT_BUFFER, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, GetFullPathNameW, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, READ_CONTROL, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
    WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, SetNamedPipeHandleState,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS,
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW,
    WaitForSingleObject,
};
#[cfg(test)]
use windows_sys::Win32::System::Threading::{INFINITE, TerminateProcess};

pub(super) struct DaemonChild {
    process: OwnedHandle,
    #[cfg(test)]
    id: u32,
}

impl DaemonChild {
    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if !self.wait_for_exit(0)? {
            return Ok(None);
        }
        let mut code = 0;
        // SAFETY: the process handle is live and the exit code output is writable.
        if unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(ExitStatus::from_raw(code)))
    }

    fn wait_for_exit(&self, milliseconds: u32) -> io::Result<bool> {
        // SAFETY: this owned process handle remains live for the wait.
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), milliseconds) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    #[cfg(test)]
    pub(super) fn id(&self) -> u32 {
        self.id
    }

    #[cfg(test)]
    pub(super) fn kill(&mut self) -> io::Result<()> {
        // SAFETY: this is a live process handle with terminate access.
        if unsafe { TerminateProcess(self.process.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn wait(&mut self) -> io::Result<()> {
        self.wait_for_exit(INFINITE).map(|_| ())
    }
}

#[cfg(test)]
impl From<std::process::Child> for DaemonChild {
    fn from(child: std::process::Child) -> Self {
        Self {
            id: child.id(),
            process: child.into(),
        }
    }
}

pub(super) fn spawn(binary: &Path, root: &Path) -> io::Result<DaemonChild> {
    let application: Vec<_> = binary.as_os_str().encode_wide().chain([0]).collect();
    let mut command_line: Vec<_> = "\""
        .encode_utf16()
        .chain(application[..application.len() - 1].iter().copied())
        .chain("\" ".encode_utf16())
        .chain(super::COMMAND.encode_utf16())
        .chain([0])
        .collect();
    let mut directory: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
    let directory = process_directory(root, &mut directory);
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // Redirecting stdio to NUL still lets Rust Command inherit the caller's pipe writers.
    // SAFETY: the strings are NUL terminated, the command line is writable, and
    // successful creation transfers ownership of both returned handles.
    unsafe {
        if CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            0, // bInheritHandles
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT,
            null(),
            directory.as_ptr(),
            &startup,
            &mut info,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let _initial_thread = OwnedHandle::from_raw_handle(info.hThread);
        Ok(DaemonChild {
            process: OwnedHandle::from_raw_handle(info.hProcess),
            #[cfg(test)]
            id: info.dwProcessId,
        })
    }
}

fn process_directory<'a>(root: &Path, path: &'a mut [u16]) -> &'a [u16] {
    let Some(Component::Prefix(prefix)) = root.components().next() else {
        return path;
    };
    let (start, unc) = match prefix.kind() {
        Prefix::VerbatimDisk(_) => (r"\\?\".len(), false),
        Prefix::VerbatimUNC(..) => (r"\\?\UN".len(), true),
        _ => return path,
    };
    if unc {
        path[start] = u16::from(b'\\');
    }
    // Match Rust Command: Windows prefers a non-verbatim cwd, but only strip the prefix
    // if Windows would resolve the resulting path without changing it.
    let candidate = &path[start..];
    let mut normalized = Vec::with_capacity(candidate.len());
    // SAFETY: the candidate remains NUL terminated and the buffer has the specified capacity.
    let count = unsafe {
        GetFullPathNameW(
            candidate.as_ptr(),
            candidate.len() as u32,
            normalized.as_mut_ptr(),
            null_mut(),
        )
    };
    if count as usize == candidate.len() - 1 {
        // SAFETY: a successful call with room for the terminator initialized exactly this length.
        unsafe { normalized.set_len(candidate.len()) };
        if normalized == candidate {
            return &path[start..];
        }
    }
    if unc {
        path[start] = u16::from(b'C');
    }
    path
}

pub(super) struct Endpoint {
    name: Vec<u16>,
    sid: String,
}

impl Endpoint {
    pub(super) fn new(project: &str) -> io::Result<Self> {
        let sid = user_sid()?;
        let name = wide(&format!(r"\\.\pipe\flux-test-{sid}-{project}"));
        Ok(Self { name, sid })
    }

    pub(super) fn connect(&self) -> io::Result<Stream> {
        // SAFETY: the pipe name is NUL terminated and remaining pointers are optional.
        let handle = unsafe {
            CreateFileW(
                self.name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE | READ_CONTROL,
                0,
                null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        let stream = match owned(handle) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            result => Stream(result?),
        };
        let mut owner = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: the handle is live; the descriptor owns all returned security pointers.
        let status = unsafe {
            GetSecurityInfo(
                stream.handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let _descriptor = LocalAllocation(descriptor);
        if sid_string(owner)? != self.sid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "untrusted Compiler Daemon pipe owner",
            ));
        }
        // SAFETY: the mode is a valid byte-mode nonblocking setting for this duplex pipe.
        if unsafe {
            SetNamedPipeHandleState(
                stream.handle(),
                &(PIPE_NOWAIT | PIPE_READMODE_BYTE),
                null(),
                null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(stream)
    }

    pub(super) fn listen(&self) -> io::Result<Listener<'_>> {
        let mut descriptor = null_mut();
        let acl = wide(&format!("O:{}D:P(A;;GA;;;{})", self.sid, self.sid));
        // SAFETY: acl is NUL terminated and success returns a LocalFree-owned descriptor.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                acl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let descriptor = LocalAllocation(descriptor);
        let pending = self.instance(&descriptor, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        Ok(Listener {
            endpoint: self,
            descriptor,
            pending,
        })
    }

    fn instance(&self, descriptor: &LocalAllocation, flags: u32) -> io::Result<Stream> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        // SAFETY: the name and security attributes live through the call. The ACL
        // allows only the current user and the pipe rejects all remote clients.
        let handle = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                PIPE_ACCESS_DUPLEX | flags,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                65536,
                65536,
                0,
                &attributes,
            )
        };
        Ok(Stream(owned(handle)?))
    }

    pub(super) fn remove(&self) -> io::Result<()> {
        // The kernel retires the name when the final server handle closes.
        Ok(())
    }
}

pub(super) struct Listener<'a> {
    endpoint: &'a Endpoint,
    descriptor: LocalAllocation,
    pending: Stream,
}

impl Listener<'_> {
    pub(super) fn accept(&mut self) -> io::Result<Option<Stream>> {
        let pipe = self.pending.handle();
        // SAFETY: this is a live server-side pipe in nonblocking mode.
        if unsafe { ConnectNamedPipe(pipe, null_mut()) } == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_PIPE_CONNECTED) => {}
                Some(ERROR_PIPE_LISTENING) => return Ok(None),
                Some(ERROR_NO_DATA) => {
                    // SAFETY: the client closed before the listener accepted this instance.
                    unsafe { DisconnectNamedPipe(pipe) };
                    return Ok(None);
                }
                _ => return Err(error),
            }
        } else {
            // A nonblocking ConnectNamedPipe can also report a transition to listening.
            let mut client = 0;
            // SAFETY: the server handle is live and the PID output is writable.
            if unsafe { GetNamedPipeClientProcessId(pipe, &mut client) } == 0 {
                return Ok(None);
            }
        }
        // Keep one listening instance alive while the accepted instance is in use.
        let next = self.endpoint.instance(&self.descriptor, 0)?;
        Ok(Some(std::mem::replace(&mut self.pending, next)))
    }
}

pub(super) struct Stream(OwnedHandle);

impl Stream {
    fn handle(&self) -> HANDLE {
        self.0.as_raw_handle()
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut count = 0;
        // SAFETY: the handle is live and the buffer is valid for the bounded count.
        if unsafe {
            ReadFile(
                self.handle(),
                buf.as_mut_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut count,
                null_mut(),
            )
        } != 0
        {
            return Ok(count as usize);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_NO_DATA) => Err(io::ErrorKind::WouldBlock.into()),
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
            _ => Err(error),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut count = 0;
        // SAFETY: the handle is live and the buffer is valid for the bounded count.
        if unsafe {
            WriteFile(
                self.handle(),
                buf.as_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut count,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if count == 0 && !buf.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(count as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the constructor produced a fresh handle and transfers sole ownership.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: the Windows allocator returned this pointer.
        unsafe { LocalFree(self.0) };
    }
}

fn user_sid() -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: GetCurrentProcess returns the process pseudo-handle and token is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = owned(token)?;
    let mut size = 0;
    // SAFETY: the null buffer queries the aligned TOKEN_USER record's required size.
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size) };
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32)
        || size < size_of::<TOKEN_USER>() as u32
    {
        return Err(error);
    }
    let mut data = vec![0_usize; (size as usize).div_ceil(size_of::<usize>())];
    // SAFETY: data is aligned and holds at least size bytes; the SID is stored inside it.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            size,
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    sid_string(unsafe { (*data.as_ptr().cast::<TOKEN_USER>()).User.Sid })
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut wide = null_mut();
    // SAFETY: the SID is owned by a live token buffer or local security descriptor.
    if unsafe { ConvertSidToStringSidW(sid, &mut wide) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _wide = LocalAllocation(wide.cast());
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated UTF-16 string.
    unsafe {
        let len = (0..)
            .find(|&index| *wide.add(index) == 0)
            .unwrap_or_default();
        String::from_utf16(std::slice::from_raw_parts(wide, len)).map_err(io::Error::other)
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
