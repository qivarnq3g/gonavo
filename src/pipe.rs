use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    ERROR_PIPE_NOT_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION, RevertToSelf,
    SECURITY_ATTRIBUTES, SecurityImpersonation, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER,
    TokenElevation, TokenImpersonationLevel, TokenSessionId, TokenUser,
    WinBuiltinAdministratorsSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ, FILE_WRITE_DATA, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, SECURITY_EFFECTIVE_ONLY, SECURITY_IMPERSONATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientSessionId,
    ImpersonateNamedPipeClient, PIPE_REJECT_REMOTE_CLIENTS, PeekNamedPipe, WaitNamedPipeW,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
};

pub const REQUEST_LIMIT: usize = 4096;
pub const RESPONSE_LIMIT: usize = 128 * 1024;
pub const IO_TIMEOUT: Duration = Duration::from_secs(4);
const PIPE_BUFFER: u32 = 256 * 1024;
const CLIENT_ACCESS: u32 = FILE_GENERIC_READ | FILE_WRITE_DATA;

pub struct Endpoint {
    name: Vec<u16>,
    sid: String,
    session: u32,
    elevated: bool,
}

struct LocalMemory(*mut std::ffi::c_void);

impl Drop for LocalMemory {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

pub struct Impersonation;

impl Drop for Impersonation {
    fn drop(&mut self) {
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
    }
}

pub struct Server(File);

impl Endpoint {
    pub fn is_elevated(&self) -> bool {
        self.elevated
    }

    pub fn current(drive: &str) -> io::Result<Self> {
        let mut token = null_mut();
        check(unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) })?;
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let sid = token_sid(token.as_raw_handle())?;
        let session = token_value(token.as_raw_handle(), TokenSessionId)?;
        let elevated = token_value(token.as_raw_handle(), TokenElevation)? != 0;
        let name = wide(&format!(
            r"\\.\pipe\Gonavo-v1-{session}-{sid}-{}",
            &drive[..1]
        ));
        Ok(Self {
            name,
            sid,
            session,
            elevated,
        })
    }

    pub fn listen(&self) -> io::Result<Server> {
        if !self.elevated {
            return Err(io::Error::from_raw_os_error(5));
        }
        let sddl = wide(&format!(
            "O:BAG:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x{CLIENT_ACCESS:x};;;{})S:(ML;;NW;;;ME)",
            self.sid
        ));
        let mut descriptor = LocalMemory(null_mut());
        check(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                1,
                &mut descriptor.0,
                null_mut(),
            )
        })?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let handle = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER,
                REQUEST_LIMIT as u32 + 4,
                0,
                &attributes,
            )
        };
        open_file(handle).map(Server)
    }

    pub fn connect(&self) -> io::Result<File> {
        let deadline = Instant::now() + IO_TIMEOUT;
        loop {
            let file = open_file(unsafe {
                CreateFileW(
                    self.name.as_ptr(),
                    CLIENT_ACCESS,
                    0,
                    null(),
                    OPEN_EXISTING,
                    SECURITY_SQOS_PRESENT | SECURITY_IMPERSONATION | SECURITY_EFFECTIVE_ONLY,
                    null_mut(),
                )
            });
            match file {
                Ok(file) => {
                    check_server_owner(file.as_raw_handle())?;
                    return Ok(file);
                }
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "Bộ lập chỉ mục đang bận",
                        ));
                    }
                    check(unsafe {
                        WaitNamedPipeW(self.name.as_ptr(), remaining.as_millis().max(1) as u32)
                    })?;
                }
                Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "Chưa chạy bộ lập chỉ mục cho ổ này trong phiên Windows hiện tại",
                    ));
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub fn impersonate(&self, pipe: &File) -> io::Result<Impersonation> {
        let handle = pipe.as_raw_handle();
        let mut session = 0;
        check(unsafe { GetNamedPipeClientSessionId(handle, &mut session) })?;
        if session != self.session {
            return Err(denied());
        }
        check(unsafe { ImpersonateNamedPipeClient(handle) })?;
        let context = Impersonation;
        let mut token = null_mut();
        check(unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) })?;
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        let handle = token.as_raw_handle();
        if token_value(handle, TokenImpersonationLevel)? < SecurityImpersonation as u32
            || token_sid(handle)? != self.sid
            || token_value(handle, TokenSessionId)? != self.session
        {
            return Err(denied());
        }
        Ok(context)
    }
}

impl Server {
    pub fn accept(&mut self, handle: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
        let pipe = self.0.as_raw_handle();
        if unsafe { ConnectNamedPipe(pipe, null_mut()) } == 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error().map(|code| code as u32) {
                Some(ERROR_NO_DATA) => return disconnect(pipe),
                Some(ERROR_PIPE_CONNECTED) => {}
                _ => return Err(error),
            }
        }
        let _ = handle(&mut self.0);
        disconnect(pipe)
    }
}

fn disconnect(pipe: HANDLE) -> io::Result<()> {
    match check(unsafe { DisconnectNamedPipe(pipe) }) {
        Err(error) if error.raw_os_error() == Some(ERROR_PIPE_NOT_CONNECTED as i32) => Ok(()),
        result => result,
    }
}

fn check_server_owner(pipe: HANDLE) -> io::Result<()> {
    let mut descriptor = LocalMemory(null_mut());
    let mut owner = null_mut();
    let error = unsafe {
        GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor.0,
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    if owner.is_null() || unsafe { IsWellKnownSid(owner, WinBuiltinAdministratorsSid) } == 0 {
        return Err(denied());
    }
    Ok(())
}

fn token_value(token: HANDLE, field: TOKEN_INFORMATION_CLASS) -> io::Result<u32> {
    let mut value = 0u32;
    let mut size = 0;
    check(unsafe {
        GetTokenInformation(token, field, (&mut value as *mut u32).cast(), 4, &mut size)
    })?;
    if size != 4 {
        return Err(denied());
    }
    Ok(value)
}

fn token_sid(token: HANDLE) -> io::Result<String> {
    let mut storage = [0usize; 32];
    let mut size = 0;
    check(unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            storage.as_mut_ptr().cast(),
            size_of_val(&storage) as u32,
            &mut size,
        )
    })?;
    let user = unsafe { &*storage.as_ptr().cast::<TOKEN_USER>() };
    let mut sid = null_mut();
    check(unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) })?;
    let _memory = LocalMemory(sid.cast());
    let chars = unsafe { (0..).map(|i| *sid.add(i)).take_while(|&c| c != 0) }.collect::<Vec<_>>();
    String::from_utf16(&chars).map_err(io::Error::other)
}

pub fn read_frame(pipe: &mut File, limit: usize) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + IO_TIMEOUT;
    let mut header = [0; 4];
    read_wait(pipe, &mut header, deadline)?;
    let size = u32::from_le_bytes(header) as usize;
    if size > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Thông điệp vượt quá kích thước cho phép",
        ));
    }
    let mut payload = vec![0; size];
    read_wait(pipe, &mut payload, deadline)?;
    Ok(payload)
}

fn read_wait(pipe: &mut File, mut output: &mut [u8], deadline: Instant) -> io::Result<()> {
    while !output.is_empty() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Hết thời gian chờ phản hồi",
            ));
        }
        let mut available = 0;
        check(unsafe {
            PeekNamedPipe(
                pipe.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        })?;
        if available == 0 {
            thread::sleep(Duration::from_millis(1));
        } else {
            let len = output.len().min(available as usize);
            let (chunk, rest) = output.split_at_mut(len);
            pipe.read_exact(chunk)?;
            output = rest;
        }
    }
    Ok(())
}

pub fn write_frame(pipe: &mut File, payload: &[u8]) -> io::Result<()> {
    let mut message = Vec::with_capacity(payload.len() + 4);
    message.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    message.extend_from_slice(payload);
    pipe.write_all(&message)
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn open_file(handle: HANDLE) -> io::Result<File> {
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn check(result: i32) -> io::Result<()> {
    if result != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Không xác minh được quyền truy cập kênh tìm kiếm",
    )
}
