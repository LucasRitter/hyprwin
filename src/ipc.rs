use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::windows::{
    fs::OpenOptionsExt,
    io::{AsRawHandle, FromRawHandle},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_LISTENING, HANDLE, HLOCAL,
    LocalFree,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_NOWAIT,
    PIPE_REJECT_REMOTE_CLIENTS, SetNamedPipeHandleState,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::core::{PCWSTR, PWSTR};

use crate::{config::Action, layout::Direction};

const WORKERS: u32 = 8;
const TIMEOUT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(15);
const HEARTBEAT: Duration = Duration::from_secs(5);
const MAX_COMMAND: usize = 128;
const MAX_HEADERS: usize = 8192;
const MAX_EVENTS: usize = 64;
type Reply = Result<Option<String>, &'static str>;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Action(Action),
    Status,
    Subscribe,
}

fn parse(text: &str) -> Result<Command, &'static str> {
    let mut words = text.split_ascii_whitespace();
    if words.next() != Some("v1") {
        return Err("invalid_version");
    }
    let name = words.next().ok_or("invalid_arguments")?;
    let arg = words.next();
    if words.next().is_some() {
        return Err("invalid_arguments");
    }
    let command = match (name, arg) {
        ("status", None) => Command::Status,
        ("subscribe", None) => Command::Subscribe,
        ("toggle-float", None) => Command::Action(Action::Float),
        ("toggle-fullscreen", None) => Command::Action(Action::Fullscreen),
        ("workspace" | "move-to-workspace", Some(number)) => {
            let number = number
                .parse::<u8>()
                .ok()
                .filter(|n| (1..=9).contains(n))
                .ok_or("invalid_arguments")?;
            Command::Action(if name == "workspace" {
                Action::Workspace(number)
            } else {
                Action::MoveToWorkspace(number)
            })
        }
        ("focus" | "swap", Some(direction)) => {
            let direction = match direction {
                "left" => Direction::Left,
                "right" => Direction::Right,
                "up" => Direction::Up,
                "down" => Direction::Down,
                _ => return Err("invalid_arguments"),
            };
            Command::Action(if name == "focus" {
                Action::Focus(direction)
            } else {
                Action::Swap(direction)
            })
        }
        (
            "status" | "subscribe" | "toggle-float" | "toggle-fullscreen" | "workspace"
            | "move-to-workspace" | "focus" | "swap",
            _,
        ) => return Err("invalid_arguments"),
        _ => return Err("unknown_command"),
    };
    Ok(command)
}

fn reply_json(reply: Reply) -> String {
    match reply {
        Ok(Some(status)) => format!(r#"{{"ok":true,"status":{status}}}"#),
        Ok(None) => r#"{"ok":true}"#.into(),
        Err(error) => format!(r#"{{"ok":false,"error":"{error}"}}"#),
    }
}

#[derive(Default)]
struct Events {
    sequence: u64,
    snapshots: VecDeque<String>,
}

impl Events {
    fn publish(&mut self, status: String) {
        if self.snapshots.back() == Some(&status) {
            return;
        }
        if self.snapshots.len() == MAX_EVENTS {
            self.snapshots.pop_front();
        }
        self.sequence += 1;
        self.snapshots.push_back(status);
    }

    fn next(&self, cursor: Option<u64>) -> Option<(u64, &'static str, &str)> {
        let first = self.sequence + 1 - self.snapshots.len() as u64;
        let (sequence, event) = match cursor {
            None => (self.sequence, "snapshot"),
            Some(cursor) if cursor == self.sequence => return None,
            Some(cursor) if cursor + 1 < first => (self.sequence, "resync"),
            Some(cursor) => (cursor + 1, "changed"),
        };
        let index = sequence.checked_sub(first)? as usize;
        Some((sequence, event, self.snapshots.get(index)?))
    }
}

pub struct Request {
    pub action: Action,
    pub deadline: Instant,
    pub reply: mpsc::Sender<Reply>,
}

pub struct Server {
    pub requests: mpsc::Receiver<Request>,
    shared: Arc<Shared>,
}

struct Shared {
    requests: mpsc::SyncSender<Request>,
    events: Mutex<Events>,
}

impl Server {
    pub fn start(port: Option<u16>, status: String) -> Result<Self, Box<dyn std::error::Error>> {
        let (send, requests) = mpsc::sync_channel(32);
        let shared = Arc::new(Shared {
            requests: send,
            events: Mutex::default(),
        });
        shared.events.lock().unwrap().publish(status);

        let (name, sid) = identity()?;
        let name = wide(&name);
        let security = wide(&format!("D:P(A;;GA;;;{sid})"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(security.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )?;
        }
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let pipes: Result<Vec<_>, _> = (0..WORKERS)
            .map(|index| {
                let access = if index == 0 {
                    PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
                } else {
                    PIPE_ACCESS_DUPLEX
                };
                let handle = unsafe {
                    CreateNamedPipeW(
                        PCWSTR(name.as_ptr()),
                        access,
                        PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                        WORKERS,
                        8192,
                        1024,
                        0,
                        Some(&security),
                    )
                };
                if handle.is_invalid() {
                    return Err(windows::core::Error::from_thread());
                }
                Ok(unsafe { File::from_raw_handle(handle.0) })
            })
            .collect();
        unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        let pipes = pipes?;

        if let Some(port) = port {
            let listener = Arc::new(TcpListener::bind((Ipv4Addr::LOCALHOST, port))?);
            let mut bytes = [0; 32];
            unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok()? };
            let token: Arc<str> = bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
                .into();
            let subscribers = Arc::new(AtomicUsize::new(0));
            for _ in 0..WORKERS {
                let (listener, token, shared, subscribers) = (
                    listener.clone(),
                    token.clone(),
                    shared.clone(),
                    subscribers.clone(),
                );
                thread::Builder::new().spawn(move || {
                    for stream in listener.incoming() {
                        let Ok(stream) = stream else { break };
                        if stream.set_nonblocking(true).is_ok() {
                            let mut wire = BufReader::new(Wire::new(stream));
                            let _ = http(&mut wire, &token, &shared, &subscribers);
                        }
                    }
                })?;
            }
            println!(
                "HyprWin HTTP: http://{}\nBearer token: {token}",
                listener.local_addr()?
            );
        }

        let subscribers = Arc::new(AtomicUsize::new(0));
        for pipe in pipes {
            let (shared, subscribers) = (shared.clone(), subscribers.clone());
            thread::Builder::new().spawn(move || pipe_worker(pipe, &shared, &subscribers))?;
        }
        Ok(Self { requests, shared })
    }

    pub fn publish(&self, status: String) {
        self.shared.events.lock().unwrap().publish(status);
    }
}

fn wide(string: &str) -> Vec<u16> {
    string.encode_utf16().chain([0]).collect()
}

fn identity() -> windows::core::Result<(String, String)> {
    let mut session = 0;
    let mut size = 0;
    // The Windows process token pseudo-handle needs no CloseHandle.
    let token = HANDLE(-4isize as _);
    unsafe {
        ProcessIdToSessionId(std::process::id(), &mut session)?;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        let mut data = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
        GetTokenInformation(
            token,
            TokenUser,
            Some(data.as_mut_ptr().cast()),
            size,
            &mut size,
        )?;
        let user = &*data.as_ptr().cast::<TOKEN_USER>();
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let result = sid.to_string();
        LocalFree(Some(HLOCAL(sid.0.cast())));
        let sid = result?;
        Ok((format!(r"\\.\pipe\hyprwin-v1-{session}-{sid}"), sid))
    }
}

pub fn pipe_name() -> windows::core::Result<String> {
    identity().map(|(name, _)| name)
}

struct Pipe(File);

impl Read for Pipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut count = 0;
        // File::read treats ERROR_NO_DATA as EOF, although a nonblocking pipe can still be open.
        match unsafe {
            ReadFile(
                HANDLE(self.0.as_raw_handle()),
                Some(buffer),
                Some(&mut count),
                None,
            )
        } {
            Ok(()) => Ok(count as usize),
            Err(error) if error.code() == ERROR_NO_DATA.to_hresult() => {
                Err(io::ErrorKind::WouldBlock.into())
            }
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

impl Write for Pipe {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Wire<T> {
    stream: T,
    deadline: Instant,
}

impl<T> Wire<T> {
    fn new(stream: T) -> Self {
        Self {
            stream,
            deadline: Instant::now() + TIMEOUT,
        }
    }

    fn reset(&mut self, timeout: Duration) {
        self.deadline = Instant::now() + timeout;
    }

    fn retry(
        &mut self,
        mut operation: impl FnMut(&mut T) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            if Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match operation(&mut self.stream) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(POLL);
                }
                result => return result,
            }
        }
    }
}

impl<T: Read> Read for Wire<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.retry(|stream| stream.read(buffer))
    }
}

impl<T: Write> Write for Wire<T> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.retry(|stream| match stream.write(buffer) {
            Ok(0) if !buffer.is_empty() => Err(io::ErrorKind::WouldBlock.into()),
            result => result,
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn line(reader: &mut impl BufRead, limit: usize) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_until(b'\n', &mut bytes)?;
    if bytes.len() > limit || bytes.pop() != Some(b'\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData.into())
}

fn execute(shared: &Shared, command: Command) -> Reply {
    match command {
        Command::Status => Ok(shared.events.lock().unwrap().snapshots.back().cloned()),
        Command::Subscribe => Err("invalid_arguments"),
        Command::Action(action) => {
            let (reply, receive) = mpsc::channel();
            shared
                .requests
                .try_send(Request {
                    action,
                    deadline: Instant::now() + TIMEOUT,
                    reply,
                })
                .map_err(|error| match error {
                    mpsc::TrySendError::Full(_) => "busy",
                    mpsc::TrySendError::Disconnected(_) => "unavailable",
                })?;
            receive.recv_timeout(TIMEOUT).unwrap_or(Err("unavailable"))
        }
    }
}

struct Subscription<'a>(&'a AtomicUsize);

impl<'a> Subscription<'a> {
    fn acquire(count: &'a AtomicUsize) -> Option<Self> {
        count
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < (WORKERS - 2) as usize).then_some(n + 1)
            })
            .ok()?;
        Some(Self(count))
    }
}

impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn stream<T: Write>(wire: &mut Wire<T>, shared: &Shared, sse: bool) -> io::Result<()> {
    let mut cursor = None;
    let mut last = Instant::now();
    loop {
        let event = shared
            .events
            .lock()
            .unwrap()
            .next(cursor)
            .map(|(sequence, event, status)| {
                cursor = Some(sequence);
                format!(r#"{{"event":"{event}","sequence":{sequence},"status":{status}}}"#)
            });
        if let Some(event) = event
            .or_else(|| (last.elapsed() >= HEARTBEAT).then(|| r#"{"event":"heartbeat"}"#.into()))
        {
            wire.reset(TIMEOUT);
            if sse {
                writeln!(wire, "data: {event}\n")?;
            } else {
                writeln!(wire, "{event}")?;
            }
            last = Instant::now();
        } else {
            thread::sleep(POLL);
        }
    }
}

fn pipe_worker(file: File, shared: &Shared, subscribers: &AtomicUsize) {
    let handle = HANDLE(file.as_raw_handle());
    let mut pipe = Pipe(file);
    loop {
        match unsafe { ConnectNamedPipe(handle, None) } {
            Ok(()) => continue,
            Err(error) if error.code() == ERROR_PIPE_LISTENING.to_hresult() => {
                thread::sleep(POLL);
                continue;
            }
            Err(error) if error.code() == ERROR_NO_DATA.to_hresult() => {}
            Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => {
                let mut wire = BufReader::new(Wire::new(&mut pipe));
                let _ = pipe_request(&mut wire, shared, subscribers);
            }
            Err(_) => break,
        }
        let _ = unsafe { DisconnectNamedPipe(handle) };
    }
}

fn pipe_request<T: Read + Write>(
    wire: &mut BufReader<Wire<T>>,
    shared: &Shared,
    subscribers: &AtomicUsize,
) -> io::Result<()> {
    let reply = match line(wire, MAX_COMMAND) {
        Ok(request) => match parse(&request) {
            Ok(Command::Subscribe) => {
                if let Some(_permit) = Subscription::acquire(subscribers) {
                    return stream(wire.get_mut(), shared, false);
                }
                Err("busy")
            }
            Ok(command) => execute(shared, command),
            Err(error) => Err(error),
        },
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Err("invalid_request"),
        Err(error) => return Err(error),
    };
    wire.get_mut().reset(TIMEOUT);
    writeln!(wire.get_mut(), "{}", reply_json(reply))?;
    // DisconnectNamedPipe discards unread data. The client closes after reading its reply.
    let _ = wire.get_mut().read(&mut [0]);
    Ok(())
}

fn http(
    wire: &mut BufReader<Wire<TcpStream>>,
    token: &str,
    shared: &Shared,
    subscribers: &AtomicUsize,
) -> io::Result<()> {
    let (request, length, authorization) = match http_headers(wire) {
        Ok(headers) => headers,
        Err(_) => return http_reply(wire.get_mut(), "400 Bad Request", Err("invalid_request")),
    };
    let authorized = authorization
        .as_deref()
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|candidate| {
            candidate.len() == token.len()
                && candidate
                    .bytes()
                    .zip(token.bytes())
                    .fold(0, |difference, (a, b)| difference | (a ^ b))
                    == 0
        });
    if !authorized {
        return http_reply(wire.get_mut(), "401 Unauthorized", Err("unauthorized"));
    }
    match request.as_str() {
        "POST /v1/command HTTP/1.1" => {
            let Some(length) = length.filter(|length| (1..=MAX_COMMAND).contains(length)) else {
                return http_reply(wire.get_mut(), "400 Bad Request", Err("invalid_request"));
            };
            let mut body = [0; MAX_COMMAND];
            let reply = match wire.read_exact(&mut body[..length]) {
                Ok(()) => match std::str::from_utf8(&body[..length]) {
                    Ok(command) => parse(command).and_then(|command| execute(shared, command)),
                    Err(_) => Err("invalid_request"),
                },
                Err(_) => Err("invalid_request"),
            };
            let status = match &reply {
                Ok(_) => "200 OK",
                Err("busy" | "unavailable") => "503 Service Unavailable",
                Err(
                    "invalid_request" | "invalid_version" | "unknown_command" | "invalid_arguments",
                ) => "400 Bad Request",
                Err(_) => "409 Conflict",
            };
            http_reply(wire.get_mut(), status, reply)
        }
        "GET /v1/events HTTP/1.1" if length.unwrap_or_default() == 0 => {
            let Some(_permit) = Subscription::acquire(subscribers) else {
                return http_reply(wire.get_mut(), "503 Service Unavailable", Err("busy"));
            };
            wire.get_mut().reset(TIMEOUT);
            write!(
                wire.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
            )?;
            stream(wire.get_mut(), shared, true)
        }
        _ => http_reply(wire.get_mut(), "404 Not Found", Err("unknown_endpoint")),
    }
}

fn http_headers(reader: &mut impl BufRead) -> io::Result<(String, Option<usize>, Option<String>)> {
    let request = line(reader, 256)?;
    let mut remaining = MAX_HEADERS;
    let mut length = None;
    let mut authorization = None;
    loop {
        let header = line(reader, remaining)?;
        if header.is_empty() {
            return Ok((request, length, authorization));
        }
        remaining = remaining
            .checked_sub(header.len() + 2)
            .ok_or(io::ErrorKind::InvalidData)?;
        let (name, value) = header.split_once(':').ok_or(io::ErrorKind::InvalidData)?;
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("Content-Length") && length.is_none() {
            length = Some(value.parse().map_err(|_| io::ErrorKind::InvalidData)?);
        } else if name.eq_ignore_ascii_case("Authorization") && authorization.is_none() {
            authorization = Some(value.into());
        } else if ["Transfer-Encoding", "Content-Length", "Authorization"]
            .iter()
            .any(|field| name.eq_ignore_ascii_case(field))
            || name
                .bytes()
                .any(|byte| !byte.is_ascii_alphanumeric() && byte != b'-')
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

fn http_reply(wire: &mut Wire<TcpStream>, status: &str, reply: Reply) -> io::Result<()> {
    let body = reply_json(reply);
    wire.reset(TIMEOUT);
    write!(
        wire,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

pub fn send(args: impl Iterator<Item = OsString>) -> Result<(), Box<dyn std::error::Error>> {
    let mut request = String::from("v1");
    for arg in args {
        let arg = arg.to_str().ok_or("IPC arguments must be UTF-8")?;
        if arg.is_empty() || !arg.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err("invalid IPC argument".into());
        }
        request.push(' ');
        request.push_str(arg);
    }
    if request.len() >= MAX_COMMAND {
        return Err("IPC command is too long".into());
    }
    let subscription = request == "v1 subscribe";
    let path = pipe_name()?;
    let deadline = Instant::now() + TIMEOUT;
    let file = loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(&path)
        {
            Ok(file) => break file,
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32)
                    && Instant::now() < deadline =>
            {
                thread::sleep(POLL)
            }
            Err(error) => return Err(format!("could not connect to HyprWin: {error}").into()),
        }
    };
    unsafe {
        SetNamedPipeHandleState(HANDLE(file.as_raw_handle()), Some(&PIPE_NOWAIT), None, None)?
    };
    let mut wire = BufReader::new(Wire::new(Pipe(file)));
    writeln!(wire.get_mut(), "{request}")?;
    loop {
        wire.get_mut().reset(TIMEOUT + HEARTBEAT);
        let response = line(&mut wire, 65536)?;
        println!("{response}");
        if response.starts_with(r#"{"ok":false,"#) {
            return Err("IPC command failed".into());
        }
        if !subscription {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_version_arguments_and_http_framing() {
        assert_eq!(
            parse("v1 workspace 9"),
            Ok(Command::Action(Action::Workspace(9)))
        );
        assert_eq!(parse("v1 workspace 0"), Err("invalid_arguments"));
        assert_eq!(parse("v1 focus north"), Err("invalid_arguments"));
        assert_eq!(parse("v1 status extra"), Err("invalid_arguments"));
        assert_eq!(parse("v2 status"), Err("invalid_version"));
        assert!(http_headers(&mut &b"POST /v1/command HTTP/1.1\r\nContent-Length: 1\r\ncontent-length: 2\r\n\r\n"[..]).is_err());
    }

    #[test]
    fn delivers_changes_and_resyncs_slow_subscribers() {
        let mut events = Events::default();
        events.publish("one".into());
        events.publish("one".into());
        events.publish("two".into());
        assert_eq!(events.next(None), Some((2, "snapshot", "two")));
        assert_eq!(events.next(Some(1)), Some((2, "changed", "two")));
        assert_eq!(events.next(Some(2)), None);
        for i in 0..MAX_EVENTS {
            events.publish(i.to_string());
        }
        assert_eq!(events.next(Some(1)).unwrap().1, "resync");
    }
}
