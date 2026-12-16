//! End-to-end test of the real proxy binary.
//!
//! Runs coffee-filter-core in an isolated profile (temp LOCALAPPDATA, port 18229)
//! that reuses this PC's installed CA, then checks blocking, exclusions, upstream
//! certificate checks, and that proxy settings are restored after stop, app exit,
//! and a crash. It changes the system proxy for a few seconds and needs internet,
//! so it only runs on request:
//!
//!     cargo test --release -- --ignored

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::Duration,
};
use winreg::{RegKey, enums::*};

const PORT: u16 = 18229;
const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
const TEST_PAC: &str = "http://127.0.0.1:1/coffee-filter-test.pac";
const TEST_LIST_URL: &str = "https://invalid.invalid/never-downloaded";

/// One network rule, plus one of each cosmetic kind on example.com, and one on dropbox.com
/// (strict CSP: inline scripts only run with our nonce). The github.com rule must never apply: it's on
/// Zen's list of sites that are never decrypted. The two generic class rules apply on any site
/// whose page uses the class (Wikipedia's logo, and one of Dropbox's layout classes, under its CSP).
const TEST_LIST: &str = "||doubleclick.net^
||github.com/robots.txt^
example.com##h1
example.com##p:has-text(documentation):remove()
example.com#%#//scriptlet('remove-attr', 'lang', 'html')
dropbox.com##footer:remove()
##.central-textlogo
##.dwg-stack__item
||jsonplaceholder.typicode.com/todos/$jsonprune=\\$.title
";

// =========================================================================
// HELPERS
// =========================================================================

struct Core {
    child:  Child,
    stdin:  Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Core {
    fn spawn(profile: &Path) -> (Self, Value) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_coffee-filter-core"))
            .env("LOCALAPPDATA", profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin    = child.stdin.take();
        let stdout   = BufReader::new(child.stdout.take().unwrap());
        let mut core = Core { child, stdin, stdout };
        let ready    = core.read();
        assert_eq!(ready["event"], "ready");
        (core, ready)
    }

    /// The next reply; problem announcements in between are skipped.
    fn read(&mut self) -> Value {
        loop {
            let mut line = String::new();
            self.stdout.read_line(&mut line).unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            if value["event"] != "problem" {
                return value;
            }
        }
    }

    fn send(&mut self, cmd: Value) -> Value {
        writeln!(self.stdin.as_mut().unwrap(), "{cmd}").unwrap();
        self.read()
    }
}

fn settings() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(KEY, KEY_READ | KEY_WRITE).unwrap()
}

fn proxy_state() -> (u32, Option<String>, Option<String>) {
    let key = settings();
    (
        key.get_value("ProxyEnable").unwrap_or(0),
        key.get_value("ProxyServer").ok(),
        key.get_value("AutoConfigURL").ok(),
    )
}

fn set_opt(name: &str, value: &Option<String>) {
    match value {
        Some(v) => settings().set_value(name, v).unwrap(),
        None => {
            let _ = settings().delete_value(name);
        }
    }
}

/// Windows curl uses the Windows trust store, like browsers do. Revocation is skipped
/// because local CAs have no revocation server (browsers don't hard-fail on that).
fn curl(url: &str, headers: &[&str]) -> String {
    let curl = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\curl.exe");
    let mut cmd = Command::new(curl);
    cmd.args(["-s", "--ssl-no-revoke", "--max-time", "20", "-o", "NUL", "-w", "%{http_code}"]);
    cmd.args(["-x", &format!("127.0.0.1:{PORT}")]);
    for h in headers {
        cmd.args(["-H", h]);
    }
    String::from_utf8(cmd.arg(url).output().unwrap().stdout).unwrap()
}

/// Status code for a badssl.com page through the proxy. badssl.com sometimes doesn't answer at
/// all, which curl reports as "000" (no reply in time); only that is tried again, so a wrong
/// answer (a bad certificate let through) still fails right away.
fn curl_badssl(url: &str) -> String {
    let mut code = curl(url, &[]);
    for _ in 0..2 {
        if code != "000" {
            break;
        }
        code = curl(url, &[]);
    }
    code
}

/// GET through the proxy (asking for compression, like a browser) and return the body.
fn curl_get(url: &str) -> String {
    let curl = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\curl.exe");
    let out  = Command::new(curl)
        .args(["-s", "--ssl-no-revoke", "--compressed", "--max-time", "20", "-x", &format!("127.0.0.1:{PORT}"), url])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A JSON reply with `title` taken out by the test list's `$jsonprune` rule.
fn assert_json_pruned() {
    let todo: Value = serde_json::from_str(&curl_get("https://jsonplaceholder.typicode.com/todos/1")).expect("JSON came back");
    assert!(todo.get("title").is_none(), "$jsonprune removed it: {todo}");
    assert_eq!(todo["id"], 1, "the rest is untouched");
    let other: Value = serde_json::from_str(&curl_get("https://jsonplaceholder.typicode.com/posts/1")).expect("JSON came back");
    assert!(other.get("title").is_some(), "addresses the rule isn't for keep everything");
}

/// POST `body` through the proxy and return what comes back.
fn curl_post(url: &str, body: &str) -> String {
    let curl = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\curl.exe");
    let out  = Command::new(curl)
        .args(["-s", "--ssl-no-revoke", "--max-time", "20", "-x", &format!("127.0.0.1:{PORT}"), "--data-raw", body, url])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

/// The proxy's answer to the tunnel request (CONNECT) itself, as curl reports it.
fn connect_code(url: &str) -> String {
    let curl = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\curl.exe");
    let out  = Command::new(curl)
        .args(["-s", "--max-time", "20", "-o", "NUL", "-w", "%{http_connect}", "-x", &format!("127.0.0.1:{PORT}"), url])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

/// Load a page through the proxy in headless Chrome and return the DOM after scripts ran.
/// Returns None when Chrome isn't installed.
fn chrome_dom(url: &str) -> Option<String> {
    chrome_dom_with(url, true)
}

/// `explicit_proxy: false` lets Chrome use Windows' settings (our PAC script), like a normal browser.
fn chrome_dom_with(url: &str, explicit_proxy: bool) -> Option<String> {
    let chrome = PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe");
    if !chrome.exists() {
        return None;
    }
    let profile = std::env::temp_dir().join(format!("coffee-filter-e2e-chrome-{}", std::process::id()));
    let _ = fs::remove_dir_all(&profile);
    // Chrome 159 stopped printing `--dump-dom` on Windows, so the page is read over Chrome's DevTools port
    let mut child = Command::new(chrome)
        .args(["--headless", "--no-first-run", "--remote-debugging-port=0"])
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(explicit_proxy.then(|| format!("--proxy-server=127.0.0.1:{PORT}")))
        .arg(url)
        .spawn()
        .expect("start Chrome");

    // Chrome writes its port and browser address here once it's listening
    let active = (0..300)
        .find_map(|_| {
            thread::sleep(Duration::from_millis(100));
            fs::read_to_string(profile.join("DevToolsActivePort")).ok().filter(|s| s.lines().count() >= 2)
        })
        .expect("Chrome's DevTools port");
    let mut lines = active.lines();
    let (port, browser) = (lines.next().unwrap().to_string(), lines.next().unwrap().to_string());

    let list = Command::new(PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\curl.exe"))
        .args(["-s", "--noproxy", "*", &format!("http://127.0.0.1:{port}/json/list")])
        .output()
        .unwrap();
    let targets: Value = serde_json::from_slice(&list.stdout).expect("DevTools targets");
    let id = targets
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["type"] == "page" && !t["url"].as_str().unwrap_or("").starts_with("chrome"))
        .and_then(|t| t["id"].as_str())
        .expect("the page's DevTools target")
        .to_string();

    // Wait for the page to load, then give its scripts a few seconds, like --virtual-time-budget did
    let mut page = DevTools::connect(&port, &format!("/devtools/page/{id}")).expect("DevTools connection");
    for _ in 0..300 {
        let loaded = page.evaluate("document.readyState === 'complete' && location.href !== 'about:blank' ? 'yes' : 'no'");
        if loaded.as_deref() == Some("yes") {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_secs(3));
    let dom = page.evaluate("document.documentElement.outerHTML").expect("the page's DOM");

    // Close Chrome, then its profile
    if let Some(mut b) = DevTools::connect(&port, &browser) {
        let _ = b.call("Browser.close", json!({}));
    }
    let _ = child.kill();
    let _ = child.wait();
    for _ in 0..40 {
        if fs::remove_dir_all(&profile).is_ok() || !profile.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    Some(dom)
}

/// The smallest DevTools client the test needs: one WebSocket, JSON calls answered by id.
struct DevTools {
    stream: TcpStream,
    next:   u64,
}

impl DevTools {
    fn connect(port: &str, path: &str) -> Option<Self> {
        let mut stream = TcpStream::connect(("127.0.0.1", port.parse::<u16>().ok()?)).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .ok()?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).ok()?;
            head.push(byte[0]);
        }
        head.starts_with(b"HTTP/1.1 101").then_some(Self { stream, next: 0 })
    }

    fn evaluate(&mut self, expression: &str) -> Option<String> {
        let result = self.call("Runtime.evaluate", json!({ "expression": expression, "returnByValue": true }))?;
        result["result"]["value"].as_str().map(String::from)
    }

    fn call(&mut self, method: &str, params: Value) -> Option<Value> {
        self.next += 1;
        let id   = self.next;
        let text = json!({ "id": id, "method": method, "params": params }).to_string().into_bytes();

        // One masked text frame; an all-zero mask leaves the bytes as they are
        let mut frame = vec![0x81u8];
        match text.len() {
            n if n < 126 => frame.push(0x80 | n as u8),
            n if n < 65536 => {
                frame.push(0x80 | 126);
                frame.extend((n as u16).to_be_bytes());
            }
            n => {
                frame.push(0x80 | 127);
                frame.extend((n as u64).to_be_bytes());
            }
        }
        frame.extend([0u8; 4]);
        frame.extend(&text);
        self.stream.write_all(&frame).ok()?;

        // Skip events until our answer arrives
        loop {
            let reply: Value = serde_json::from_slice(&self.read_message()?).ok()?;
            if reply["id"] == id {
                return Some(reply["result"].clone());
            }
        }
    }

    fn read_message(&mut self) -> Option<Vec<u8>> {
        let mut message = Vec::new();
        loop {
            let mut head = [0u8; 2];
            self.stream.read_exact(&mut head).ok()?;
            let mut len = (head[1] & 0x7f) as u64;
            if len == 126 {
                let mut b = [0u8; 2];
                self.stream.read_exact(&mut b).ok()?;
                len = u16::from_be_bytes(b) as u64;
            } else if len == 127 {
                let mut b = [0u8; 8];
                self.stream.read_exact(&mut b).ok()?;
                len = u64::from_be_bytes(b);
            }
            let mut payload = vec![0u8; len as usize];
            self.stream.read_exact(&mut payload).ok()?;
            message.extend(payload);
            if head[0] & 0x80 != 0 {
                return Some(message);
            }
        }
    }
}

/// Temp profile with this PC's CA, a one-rule test list, and its own port.
fn make_profile() -> PathBuf {
    let real    = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("CoffeeFilter");
    let profile = std::env::temp_dir().join(format!("coffee-filter-e2e-{}", std::process::id()));
    let dir     = profile.join("CoffeeFilter");
    fs::create_dir_all(dir.join("lists")).unwrap();

    for file in ["ca.cer", "ca.key.dpapi", "scriptlets.json"] {
        fs::copy(real.join(file), dir.join(file)).expect("install the certificate from the app first");
    }
    // Same file name the core uses for a cached list: name plus a hash of its URL
    let hash = sha1_smol::Sha1::from(TEST_LIST_URL).digest().to_string();
    fs::write(dir.join("lists").join(format!("Test-{}.txt", &hash[..8])), TEST_LIST).unwrap();
    fs::write(
        dir.join("config.json"),
        json!({
            "port": PORT,
            "exclusions": [],
            "lists": [{ "name": "Test", "url": TEST_LIST_URL, "enabled": true, "kind": "custom" }],
        })
        .to_string(),
    )
    .unwrap();
    profile
}

// =========================================================================
// TEST
// =========================================================================

#[test]
#[ignore = "changes the system proxy and needs internet; run with --ignored"]
fn proxy_end_to_end() {
    let original = proxy_state();
    let profile  = make_profile();

    // Pretend another tool (like Zen) set a PAC script, which would override our proxy
    set_opt("AutoConfigURL", &Some(TEST_PAC.into()));
    let before = proxy_state();

    let result = std::panic::catch_unwind(|| {
        // Start: the user's PAC is replaced by ours
        let (mut core, ready) = Core::spawn(&profile);
        assert_eq!(ready["status"]["rules"], 9);
        assert_eq!(ready["status"]["cert_installed"], true);
        assert_eq!(core.send(json!({ "cmd": "start" }))["ok"], true);
        // Windows is pointed at our PAC script, which the proxy serves
        let (enabled, _, pac) = proxy_state();
        assert_eq!(enabled, 0, "PAC only, no fixed proxy");
        let pac = pac.expect("PAC URL set");
        assert!(pac.starts_with(&format!("http://127.0.0.1:{PORT}/proxy-")) && pac.ends_with(".pac"), "{pac}");
        let direct = |url: &str| {
            let out = Command::new(PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\curl.exe"))
                .args(["-s", "--noproxy", "*", "-w", "\n%{http_code}", url])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let script = direct(&pac);
        assert!(direct(&format!("http://127.0.0.1:{PORT}/proxy.pac")).ends_with("404"), "the PAC path can't be guessed");
        assert!(script.contains("FindProxyForURL") && script.contains(&format!("PROXY 127.0.0.1:{PORT}")), "{script}");
        assert!(script.contains("192.168.0.0") && script.contains("return \"DIRECT\""), "home network and non-web traffic go direct");

        // A second core on the same profile refuses to start, so it can't switch the first one off
        let second = Command::new(env!("CARGO_BIN_EXE_coffee-filter-core")).env("LOCALAPPDATA", &profile).stdin(Stdio::null()).output().unwrap();
        assert!(String::from_utf8_lossy(&second.stdout).contains("already running"));
        assert_eq!(proxy_state().0, 0);
        assert!(proxy_state().2.is_some_and(|p| p == pac), "first core still in charge");

        // Filtering
        let ad = "https://securepubads.g.doubleclick.net/tag/js/gpt.js";
        assert_eq!(curl("https://example.com/", &[]), "200", "clean site loads");
        assert_eq!(curl(ad, &["Sec-Fetch-Dest: script", "Referer: https://news.example/"]), "403", "ad blocked");
        assert_eq!(curl("https://doubleclick.net/", &["Sec-Fetch-Dest: document"]), "403", "blocked page load");
        assert_json_pruned();
        // A site that can't be reached gets a 502, and the detailed log says why
        assert_eq!(core.send(json!({ "cmd": "set_detailed_log", "enabled": true }))["ok"], true);
        assert_eq!(curl_badssl("https://self-signed.badssl.com/"), "502", "bad upstream cert refused");
        assert_eq!(curl_badssl("https://expired.badssl.com/"), "502", "expired upstream cert refused");
        assert_eq!(curl_badssl("https://wrong.host.badssl.com/"), "502", "a certificate for another name is refused");
        assert_eq!(core.send(json!({ "cmd": "set_detailed_log", "enabled": false }))["ok"], true);
        let log = fs::read_to_string(profile.join(r"CoffeeFilter\debug.log")).unwrap_or_default();
        assert!(log.contains("upstream error https://self-signed.badssl.com/"), "{log}");
        assert!(log.contains("connect self-signed.badssl.com:443 from 127.0.0.1:"), "{log}");

        // Cosmetic filtering in a real browser: hide (CSS), procedural (script), AdGuard scriptlet, strict CSP
        if let Some(dom) = chrome_dom("https://example.com/") {
            assert!(dom.contains("h1{display:none!important}"), "hide rule injected");
            assert!(!dom.contains("documentation examples"), "procedural :has-text():remove() ran");
            assert!(!dom.contains("<html lang="), "AdGuard remove-attr scriptlet ran");

            // The page script's address is answered by Coffee Filter with selectors, never sent to the site
            let endpoint = dom.split("const endpoint = \"").nth(1).and_then(|rest| rest.split('"').next()).expect("generic rules address in the page");
            assert!(endpoint.starts_with("/.coffee-filter-"), "{endpoint}");
            let body = r#"{"url":"https://example.com/","classes":["central-textlogo","nothing-here"]}"#;
            assert_eq!(curl_post(&format!("https://example.com{endpoint}"), body), r#"[".central-textlogo"]"#);
        }
        if let Some(dom) = chrome_dom_with("https://example.com/", false) {
            assert!(dom.contains("h1{display:none!important}"), "a browser on Windows' settings goes through the PAC script into Coffee Filter");
        }
        if let Some(dom) = chrome_dom("https://www.dropbox.com/") {
            assert!(dom.contains("<script nonce="), "script injected");
            assert!(!dom.contains("<footer"), "injected script ran despite Dropbox's CSP");
            assert!(dom.contains(".dwg-stack__item{display:none!important}"), "generic rule fetched and applied under Dropbox's CSP");
        }

        // Generic rules: the page script reports the class names it sees, and only matching
        // generic rules come back and hide them
        if let Some(dom) = chrome_dom("https://www.wikipedia.org/") {
            assert!(dom.contains(".central-textlogo{display:none!important}"), "generic class rule hides Wikipedia's logo");
            assert!(!dom.contains(".dwg-stack__item{display"), "rules for classes the page doesn't use aren't sent");
        }

        // Zen's never-decrypted sites are tunneled untouched, so their rules never apply
        assert_ne!(curl("https://github.com/robots.txt", &["Sec-Fetch-Dest: document"]), "403", "github.com is never decrypted");

        // Exclusions: tunneled untouched, so no blocking and curl sees the real (bad) cert itself
        let reply = core.send(json!({ "cmd": "set_exclusions", "hosts": ["*.DoubleClick.net", "badssl.com", "not a host"] }));
        assert_eq!(reply["status"]["exclusions"], json!(["badssl.com", "doubleclick.net"]));
        assert_ne!(curl(ad, &["Sec-Fetch-Dest: script"]), "403", "excluded host not filtered");
        assert_eq!(curl("https://self-signed.badssl.com/", &[]), "000", "excluded host not decrypted");

        // An app with its own certificate store (like a pinned app) rejects ours. OpenSSL uses its own bundle.
        let openssl  = PathBuf::from(r"C:\Program Files\Git\usr\bin\openssl.exe");
        let verifies = || {
            let out = Command::new(&openssl)
                .args(["s_client", "-proxy", &format!("127.0.0.1:{PORT}"), "-connect", "www.wikipedia.org:443", "-servername", "www.wikipedia.org", "-verify_return_error"])
                .stdin(Stdio::null())
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).contains("Verify return code: 0 (ok)")
        };
        if openssl.exists() {
            assert!(!verifies(), "decrypted, so OpenSSL refuses our certificate");

            // Like Zen: the site it refused is tunneled from then on, so OpenSSL sees the real one
            // (the refusal is noticed in the background, so give it a moment)
            let tunneled = (0..20).any(|_| {
                thread::sleep(Duration::from_millis(250));
                verifies()
            });
            assert!(tunneled, "tunneled after the refusal");
        }

        // Connection problems Coffee Filter caused are reported per host
        let problems = core.send(json!({ "cmd": "status" }))["status"]["problems"].clone();
        let kind_of  = |host: &str| problems.as_array().unwrap().iter().find(|p| p["host"] == host).map(|p| p["kind"].clone());
        assert_eq!(kind_of("self-signed.badssl.com"), None, "fails in browsers too, not ours");
        if PathBuf::from(r"C:\Program Files\Git\usr\bin\openssl.exe").exists() {
            assert_eq!(kind_of("www.wikipedia.org"), Some(json!("app_rejected_certificate")), "{problems}");
        }
        assert_eq!(kind_of("example.com"), None, "working sites aren't problems");

        // Clear decrypts the site again
        if openssl.exists() {
            assert_eq!(core.send(json!({ "cmd": "clear_problems" }))["ok"], true);
            assert!(!verifies(), "decrypted again after Clear");
        }

        let status = core.send(json!({ "cmd": "status" }))["status"].clone();
        assert!(status["blocked"].as_u64().unwrap() >= 1);
        assert!(status["allowed"].as_u64().unwrap() >= 1);
        for list in ["exclusions", "excluded_apps", "lists", "userscripts"] {
            assert!(status[list].is_array(), "full status has {list}");
        }

        // Brief status (for polling) leaves out the settings lists and keeps everything else
        let brief = core.send(json!({ "cmd": "status", "brief": true }))["status"].clone();
        for list in ["exclusions", "excluded_apps", "lists", "userscripts"] {
            assert!(brief.get(list).is_none(), "brief status leaves out {list}");
        }
        for field in ["running", "cert_installed", "cert_renewal", "blocked", "allowed", "rules", "port", "problems", "detailed_log"] {
            assert!(brief.get(field).is_some(), "brief status keeps {field}");
        }
        assert_eq!(brief["running"], true);

        // A public name that points at this PC is refused for tunnels on other ports (DNS rebinding)
        assert_eq!(connect_code("https://localtest.me:8443/"), "403", "localtest.me resolves to 127.0.0.1");

        // Bad input is rejected without killing the core
        assert_eq!(core.send(json!({ "cmd": "nope" }))["ok"], false);
        assert_eq!(core.send(json!({ "cmd": "add_list", "name": "x", "url": "file:///C:/x" }))["ok"], false);

        // Stop restores everything, including the PAC
        assert_eq!(core.send(json!({ "cmd": "stop" }))["ok"], true);
        assert_eq!(proxy_state(), before);

        // App exits (stdin closes): core restores and exits
        assert_eq!(core.send(json!({ "cmd": "start" }))["ok"], true);
        drop(core.stdin.take());
        assert!(core.child.wait().unwrap().success());
        assert_eq!(proxy_state(), before);

        // Crash: settings stay ours until the next launch restores them. This launch loads the
        // saved engine, and its $jsonprune rules with it
        let (mut core, _) = Core::spawn(&profile);
        assert_eq!(core.send(json!({ "cmd": "start" }))["ok"], true);
        assert_json_pruned();
        core.child.kill().unwrap();
        let _ = core.child.wait();
        assert!(proxy_state().2.is_some_and(|p| p.starts_with(&format!("http://127.0.0.1:{PORT}/proxy-"))), "still ours until next launch");
        let (mut core, _) = Core::spawn(&profile);
        assert_eq!(proxy_state(), before);
        drop(core.stdin.take());
        let _ = core.child.wait();

        // Crash with a damaged backup: the next launch can't put the old setting back, but it
        // still takes ours out, so Windows isn't left pointing at a proxy that's gone
        let (mut core, _) = Core::spawn(&profile);
        assert_eq!(core.send(json!({ "cmd": "start" }))["ok"], true);
        core.child.kill().unwrap();
        let _ = core.child.wait();
        fs::write(profile.join(r"CoffeeFilter\proxy-backup.json"), "{").unwrap();
        let (mut core, _) = Core::spawn(&profile);
        assert!(!proxy_state().2.is_some_and(|p| p.starts_with(&format!("http://127.0.0.1:{PORT}/proxy-"))), "ours is gone");
        drop(core.stdin.take());
        let _ = core.child.wait();
    });

    // Put the real settings back no matter what happened
    let key = settings();
    key.set_value("ProxyEnable", &original.0).unwrap();
    set_opt("ProxyServer", &original.1);
    set_opt("AutoConfigURL", &original.2);
    let _ = fs::remove_dir_all(&profile);

    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
