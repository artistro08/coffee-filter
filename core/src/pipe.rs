//! The private pipe between the running core and the Chrome helper (`extension.rs`).
//!
//! Only this user's account can open it (DACL with the user's SID alone, no remote clients),
//! the name can't be taken over (the first instance is ours or we don't serve), and each side
//! checks the other process is this same exe. The MSIX install folder is write-protected, so
//! a matching path means the genuine binary.

use crate::extension::{MAX_MESSAGE, Request};
use serde_json::{Value, json};
use std::{ffi::c_void, fs::File, io, os::windows::io::AsRawHandle, path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    sync::{mpsc, oneshot},
    time::timeout,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree},
        Security::{
            Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
            GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::{
            Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
            Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
        },
    },
    core::{HSTRING, PWSTR},
};

/// A request from the helper and where its reply goes.
pub type Incoming = (Request, oneshot::Sender<Value>);

/// Per user (pipe names are shared by every account on the PC, so another one can't take ours
/// first) and per data folder (a test core never meets the real one).
pub fn name() -> String {
    format!(r"\\.\pipe\CoffeeFilter-{}-{}", user_sid().unwrap_or_default(), crate::profile_hash())
}

/// The full path of a process's exe.
fn exe_of(pid: u32) -> Option<PathBuf> {
    // SAFETY: the handle is checked and closed below; the buffer outlives the call.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let found   = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        found.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// Whether process `pid` runs this same exe.
pub fn same_exe(pid: u32) -> bool {
    match (exe_of(pid), std::env::current_exe()) {
        (Some(theirs), Ok(ours)) => theirs.to_string_lossy().eq_ignore_ascii_case(&ours.to_string_lossy()),
        _ => false,
    }
}

/// This user's SID as text (`S-1-5-21-...`).
fn user_sid() -> io::Result<String> {
    // SAFETY: token and string are checked and freed; the buffer holds the TOKEN_USER.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let mut buf = vec![0u64; 64];
        let mut len = 0u32;
        let got     = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr().cast()), (buf.len() * 8) as u32, &mut len);
        let _ = CloseHandle(token);
        got?;
        let user    = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let text = sid.to_string();
        let _ = LocalFree(Some(HLOCAL(sid.0.cast())));
        text.map_err(io::Error::other)
    }
}

/// A pipe instance only this user can open, local clients only, and not from lower-trust
/// processes (sandboxed browser tabs run at low integrity).
fn create(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let sddl = HSTRING::from(format!("D:P(A;;GA;;;{})S:(ML;;NWNRNX;;;ME)", user_sid()?));
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor is freed after the pipe is created (the pipe keeps its own copy).
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut descriptor, None)?;
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength:              size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle:       false.into(),
        };
        let server = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, &mut attributes as *mut _ as *mut c_void);
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        server
    }
}

/// Serve the helper: each request goes to the core's command loop over `tx`.
pub fn serve(tx: mpsc::Sender<Incoming>) {
    serve_with(&name(), tx, same_exe);
}

/// `check` decides which client processes may talk; always [`same_exe`] outside tests.
fn serve_with(name: &str, tx: mpsc::Sender<Incoming>, check: fn(u32) -> bool) {
    // Someone else holding the name gets nothing from us, and we never answer through it
    let mut server = match create(name, true) {
        Ok(server) => server,
        Err(e) => {
            eprintln!("extension pipe not served: {e}");
            return;
        }
    };
    let name = name.to_string();
    tokio::spawn(async move {
        loop {
            let connected = server.connect().await;
            // A fresh instance per client (a reused one keeps the last client's closed state)
            let mut current = match create(&name, false) {
                Ok(next) => std::mem::replace(&mut server, next),
                Err(e) => {
                    eprintln!("extension pipe stopped: {e}");
                    return;
                }
            };
            if connected.is_ok() {
                answer(&mut current, &tx, check).await;
            }
        }
    });
}

/// One request, one reply, then hang up.
async fn answer(server: &mut NamedPipeServer, tx: &mpsc::Sender<Incoming>, check: fn(u32) -> bool) {
    let mut pid = 0u32;
    // SAFETY: the handle belongs to `server`, which outlives the call.
    let known = unsafe { GetNamedPipeClientProcessId(HANDLE(server.as_raw_handle()), &mut pid) }.is_ok();
    if !known || !check(pid) {
        return;
    }

    let mut line = Vec::new();
    let read     = timeout(Duration::from_secs(2), BufReader::new(&mut *server).take(MAX_MESSAGE as u64).read_until(b'\n', &mut line)).await;
    let reply    = match read {
        Ok(Ok(_)) if line.ends_with(b"\n") => match serde_json::from_slice::<Request>(&line[..line.len() - 1]) {
            Ok(request) => {
                let (done, result) = oneshot::channel();
                if tx.send((request, done)).await.is_err() {
                    return;
                }
                // Turning blocking on can take a while (the first start loads the certificate)
                match timeout(Duration::from_secs(25), result).await {
                    Ok(Ok(reply)) => reply,
                    _ => return,
                }
            }
            Err(_) => json!({ "ok": false, "error": "Unknown request." }),
        },
        _ => return,
    };
    let mut out = reply.to_string().into_bytes();
    out.push(b'\n');
    if timeout(Duration::from_secs(2), server.write_all(&out)).await.is_ok() {
        // Hanging up throws away anything unread, so wait for the helper to read and close
        let _ = timeout(Duration::from_secs(2), server.read(&mut [0u8; 1])).await;
    }
}

/// Open the running core's pipe, refusing any server that isn't this same exe.
pub fn connect() -> io::Result<File> {
    connect_to(&name())
}

fn connect_to(name: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // SECURITY_SQOS_PRESENT with anonymous: the server can't act as this user
    const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
    let pipe = std::fs::OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_SQOS_PRESENT).open(name)?;
    let mut pid = 0u32;
    // SAFETY: the handle belongs to `pipe`, which outlives the call.
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }?;
    if !same_exe(pid) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "not Coffee Filter"));
    }
    Ok(pipe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::windows::named_pipe::ClientOptions;

    /// A pipe name of its own per test.
    fn test_name(tag: &str) -> String {
        format!(r"\\.\pipe\CoffeeFilter-test-{tag}-{}", std::process::id())
    }

    #[test]
    fn same_exe_matches_only_our_own_binary() {
        assert!(same_exe(std::process::id()));
        let mut child = std::process::Command::new("cmd.exe").args(["/c", "ping", "-n", "3", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        assert!(!same_exe(child.id()));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[tokio::test]
    async fn pipes_are_refused_unless_ours_and_squatters_win_nothing() {
        let name = test_name("refuse");
        let (tx, mut rx) = mpsc::channel(1);
        serve_with(&name, tx, |_| false);
        let client = ClientOptions::new().open(&name).unwrap();
        client.writable().await.unwrap();
        let _ = client.try_write(b"{\"cmd\":\"status\",\"host\":null}\n");
        let mut buf = [0u8; 16];
        let read = timeout(Duration::from_secs(3), async {
            client.readable().await.unwrap();
            client.try_read(&mut buf)
        })
        .await
        .unwrap();
        assert!(!matches!(read, Ok(n) if n > 0), "a refused client got a reply");
        assert!(rx.try_recv().is_err(), "a refused client's request reached the core");

        // The name is held by someone else: we don't serve, and creating fails
        let name = test_name("squat");
        let _squatter = ServerOptions::new().first_pipe_instance(true).create(&name).unwrap();
        assert!(create(&name, true).is_err());
    }

    #[tokio::test]
    async fn a_silent_client_times_out_and_the_next_is_served() {
        let name = test_name("silent");
        let (tx, mut rx) = mpsc::channel::<Incoming>(1);
        serve_with(&name, tx, |_| true);
        tokio::spawn(async move {
            while let Some((_, reply)) = rx.recv().await {
                let _ = reply.send(json!({ "ok": true }));
            }
        });

        // Stays connected and says nothing; the next client waits on the spare instance
        let _silent = ClientOptions::new().open(&name).unwrap();
        let mut client = loop {
            match ClientOptions::new().open(&name) {
                Ok(c) => break c,
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        };
        client.write_all(b"{\"cmd\":\"status\",\"host\":null}\n").await.unwrap();
        let mut reply = String::new();
        timeout(Duration::from_secs(4), BufReader::new(&mut client).read_line(&mut reply)).await.expect("a silent client held the pipe").unwrap();
        assert_eq!(reply.trim(), r#"{"ok":true}"#);
    }

    #[test]
    fn the_helper_refuses_a_server_that_isnt_coffee_filter() {
        // Another program serves the name (PowerShell here); connecting must be refused
        let name   = test_name("fake");
        let short  = name.trim_start_matches(r"\\.\pipe\");
        let script = format!("$s = [IO.Pipes.NamedPipeServerStream]::new('{short}'); $s.WaitForConnection(); Start-Sleep 3");
        let mut fake = std::process::Command::new("powershell.exe").args(["-NoProfile", "-Command", &script]).spawn().unwrap();
        let result = (0..100).find_map(|_| match connect_to(&name) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::thread::sleep(Duration::from_millis(100));
                None
            }
            other => Some(other),
        });
        let _ = fake.kill();
        let _ = fake.wait();
        assert_eq!(result.expect("the fake server never came up").unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
