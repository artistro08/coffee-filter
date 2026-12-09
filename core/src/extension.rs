//! Chrome extension link (Chrome native messaging).
//!
//! Chrome starts this exe with the calling extension's origin as the first argument; that
//! copy runs [`helper`]: it reads one message from Chrome, passes it over the private pipe
//! (`pipe.rs`) to the running core, and hands the reply back. Only the four [`Request`]s get
//! through, and only from the one pinned extension.

use serde::{Deserialize, Serialize};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::IpAddr,
    time::Duration,
};

/// The Coffee Filter extension (its ID comes from the `key` in extension/manifest.json; the
/// tests' `Origin` constants must match).
pub const ORIGIN: &str = "chrome-extension://khphkgepnpppobjgbapdeofkblnmimjg/";
pub const HOST_NAME: &str = "me.devingreen.coffee_filter";
/// Largest message either way; the real ones are under 200 bytes.
pub const MAX_MESSAGE: usize = 4096;

#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Status { host: Option<String> },
    SetBlocking { on: bool, host: Option<String> },
    /// The tab's whole site (root domain), or with `only` just its own address.
    Exclude {
        host: String,
        #[serde(default)]
        only: bool,
    },
    /// Stop excluding the tab's whole site, or with `only` just its own address.
    Include {
        host: String,
        #[serde(default)]
        only: bool,
    },
}

/// One Chrome message: a 4-byte native-endian length, then that many bytes of JSON.
pub fn read_message(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_ne_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(body)
}

pub fn write_message(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    w.write_all(&(body.len() as u32).to_ne_bytes())?;
    w.write_all(body)?;
    w.flush()
}

/// The site a whole-site exclusion covers: `example.com` for `shop.example.com`,
/// `bbc.co.uk` for `www.bbc.co.uk`. None for addresses and bare suffixes.
pub fn root_domain(host: &str) -> Option<String> {
    let host = crate::normalize_host(host)?;
    if host.parse::<IpAddr>().is_ok() {
        return None;
    }
    psl::domain_str(&host).map(str::to_string)
}

/// The saved exclusions that cover `host` (the site itself or a parent site).
pub fn covering(exclusions: &[String], host: &str) -> Vec<String> {
    exclusions.iter().filter(|e| crate::net::on_domain_list(&[e.as_str()], host)).cloned().collect()
}

/// The entry an Exclude adds: the whole site, or with `only` the tab's own address.
pub fn entry_for(host: &str, only: bool) -> Option<String> {
    let site = root_domain(host)?;
    if only { crate::normalize_host(host) } else { Some(site) }
}

/// Include: drop what makes the site excluded, or with `only` just the tab's own address.
pub fn remove_for(exclusions: &mut Vec<String>, host: &str, only: bool) {
    let target = if only { crate::normalize_host(host) } else { root_domain(host) };
    let Some(target) = target else { return };
    if only {
        exclusions.retain(|e| *e != target);
    } else {
        let covering = covering(exclusions, &target);
        exclusions.retain(|e| !covering.contains(e));
    }
}

/// What the popup shows for the tab: its site, whether the whole site or just this address is
/// excluded, and whether the tab is excluded at all (the icon).
pub fn describe(exclusions: &[String], host: Option<&str>) -> serde_json::Value {
    let site = host.and_then(root_domain);
    serde_json::json!({
        "site":          site,
        "site_excluded": site.as_deref().is_some_and(|s| !covering(exclusions, s).is_empty()),
        "host_excluded": host.and_then(crate::normalize_host).is_some_and(|h| exclusions.contains(&h)),
        "excluded":      host.is_some_and(|h| !covering(exclusions, h).is_empty()),
    })
}

/// The `chrome-host.json` Chrome reads to find and trust the helper.
pub fn host_manifest(exe: &str) -> String {
    serde_json::json!({
        "name":            HOST_NAME,
        "description":     "Coffee Filter",
        "path":            exe,
        "type":            "stdio",
        "allowed_origins": [ORIGIN],
    })
    .to_string()
}

/// Point Chrome at the helper. Only in the installed app: a core run from a build folder or a
/// test must never take over the real registration.
pub fn register() {
    if !packaged() {
        return;
    }
    let (Some(local), Ok(dir)) = (std::env::var_os("LOCALAPPDATA"), crate::config::data_dir()) else { return };
    let exe      = std::path::Path::new(&local).join(r"Microsoft\WindowsApps\coffee-filter-core.exe");
    let file     = dir.join("chrome-host.json");
    let manifest = host_manifest(&exe.to_string_lossy());
    if std::fs::read_to_string(&file).ok().as_deref() != Some(manifest.as_str())
        && let Err(e) = crate::config::write_atomic(&file, manifest.as_bytes())
    {
        eprintln!("chrome-host.json: {e}");
        return;
    }

    let key   = format!(r"Software\Google\Chrome\NativeMessagingHosts\{HOST_NAME}");
    let value = file.to_string_lossy().to_string();
    let Ok((key, _)) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).create_subkey(key) else { return };
    if key.get_value::<String, _>("").ok().as_deref() != Some(value.as_str()) {
        let _ = key.set_value("", &value);
    }
}

fn packaged() -> bool {
    use windows::Win32::{Foundation::APPMODEL_ERROR_NO_PACKAGE, Storage::Packaging::Appx::GetCurrentPackageFullName};
    let mut len = 0u32;
    // SAFETY: asks only for the length (no buffer).
    let result = unsafe { GetCurrentPackageFullName(&mut len, None) };
    result != APPMODEL_ERROR_NO_PACKAGE
}

/// Helper mode (Chrome started this copy). Returns the exit code.
pub fn helper(origin: &str) -> i32 {
    // Chrome passes the caller's origin; Chrome itself only lets ORIGIN start us, this is a
    // second lock in case someone else starts the exe
    if origin != ORIGIN {
        return 2;
    }
    // Never leave Chrome waiting on a stuck core
    std::thread::spawn(|| {
        // Longer than the core waits on a slow start (pipe.rs)
        std::thread::sleep(Duration::from_secs(30));
        std::process::exit(1);
    });

    let reply = match read_message(&mut io::stdin().lock()) {
        Ok(body) => forward(&body),
        Err(_) => return 1,
    };
    match write_message(&mut io::stdout().lock(), &reply) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn failure(error: &str) -> Vec<u8> {
    serde_json::json!({ "ok": false, "error": error }).to_string().into_bytes()
}

/// Pass one checked request to the running core and return its reply line.
fn forward(body: &[u8]) -> Vec<u8> {
    let Ok(request) = serde_json::from_slice::<Request>(body) else { return failure("Unknown request.") };
    let Ok(mut pipe) = crate::pipe::connect() else { return failure("Coffee Filter isn't running.") };

    let mut line = serde_json::to_vec(&request).expect("plain enum");
    line.push(b'\n');
    if pipe.write_all(&line).is_err() {
        return failure("Coffee Filter didn't answer.");
    }
    let mut reply = Vec::new();
    match BufReader::new(pipe).take(MAX_MESSAGE as u64).read_until(b'\n', &mut reply) {
        Ok(_) if reply.ends_with(b"\n") => {
            reply.pop();
            reply
        }
        _ => failure("Coffee Filter didn't answer."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_length_is_refused_without_reading() {
        let mut r = io::Cursor::new(u32::MAX.to_ne_bytes().to_vec());
        assert_eq!(read_message(&mut r).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn short_message_is_eof() {
        let mut bytes = 10u32.to_ne_bytes().to_vec();
        bytes.extend(b"ab");
        assert_eq!(read_message(&mut io::Cursor::new(bytes)).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn framing_round_trips() {
        let mut out = Vec::new();
        write_message(&mut out, br#"{"cmd":"status","host":null}"#).unwrap();
        assert_eq!(read_message(&mut io::Cursor::new(out)).unwrap(), br#"{"cmd":"status","host":null}"#);
    }

    #[test]
    fn only_the_four_requests_parse() {
        assert!(serde_json::from_str::<Request>(r#"{"cmd":"set_exclusions","hosts":[]}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"cmd":"exclude","host":"a.com","x":1}"#).is_err());
        assert_eq!(serde_json::from_str::<Request>(r#"{"cmd":"exclude","host":"a.com"}"#).unwrap(), Request::Exclude { host: "a.com".into(), only: false });
        assert!(serde_json::from_str::<Request>(r#"{"cmd":"set_blocking","on":"yes"}"#).is_err());
        assert_eq!(serde_json::from_str::<Request>(r#"{"cmd":"set_blocking","on":false}"#).unwrap(), Request::SetBlocking { on: false, host: None });
    }

    #[test]
    fn root_domains() {
        assert_eq!(root_domain("shop.example.com").as_deref(), Some("example.com"));
        assert_eq!(root_domain("www.bbc.co.uk").as_deref(), Some("bbc.co.uk"));
        assert_eq!(root_domain("Example.COM.").as_deref(), Some("example.com"));
        assert_eq!(root_domain("co.uk"), None);
        assert_eq!(root_domain("localhost"), None);
        assert_eq!(root_domain("192.168.1.1"), None);
        assert_eq!(root_domain("bad host.com"), None);
        assert_eq!(root_domain("me.github.io").as_deref(), Some("me.github.io"));
        assert_eq!(root_domain("github.io"), None);
        assert_eq!(root_domain("www.xn--bcher-kva.de").as_deref(), Some("xn--bcher-kva.de"));
        assert_eq!(root_domain("bücher.de"), None);
    }

    #[test]
    fn covering_finds_root_and_subdomain_entries() {
        let list: Vec<String> = vec!["example.com".into(), "other.com".into(), "shop.example.com".into()];
        assert_eq!(covering(&list, "shop.example.com"), vec!["example.com", "shop.example.com"]);
        assert_eq!(covering(&list, "www.example.com"), vec!["example.com"]);
        assert!(covering(&list, "notexample.com").is_empty());
    }

    #[test]
    fn whole_site_or_only_this_address() {
        assert_eq!(entry_for("lauranstar.editor.wix.com", false).as_deref(), Some("wix.com"));
        assert_eq!(entry_for("lauranstar.editor.wix.com", true).as_deref(), Some("lauranstar.editor.wix.com"));
        assert_eq!(entry_for("192.168.1.1", true), None);

        let mut list: Vec<String> = vec!["shop.wix.com".into(), "wix.com".into(), "other.com".into()];
        remove_for(&mut list, "shop.wix.com", true);
        assert_eq!(list, vec!["wix.com", "other.com"]);
        list.push("shop.wix.com".into());
        remove_for(&mut list, "shop.wix.com", false);
        assert_eq!(list, vec!["other.com", "shop.wix.com"], "stopping the whole site leaves a subdomain someone excluded on its own");
    }

    #[test]
    fn describe_names_the_site_and_what_covers_the_tab() {
        let list: Vec<String> = vec!["wix.com".into()];
        let d = describe(&list, Some("editor.wix.com"));
        assert_eq!((d["site"].as_str(), d["site_excluded"].as_bool(), d["host_excluded"].as_bool(), d["excluded"].as_bool()), (Some("wix.com"), Some(true), Some(false), Some(true)));

        let list: Vec<String> = vec!["editor.wix.com".into()];
        let d = describe(&list, Some("editor.wix.com"));
        assert_eq!((d["site_excluded"].as_bool(), d["host_excluded"].as_bool(), d["excluded"].as_bool()), (Some(false), Some(true), Some(true)));

        let d = describe(&list, None);
        assert_eq!((d["site"].is_null(), d["excluded"].as_bool()), (true, Some(false)));
    }

    #[test]
    fn host_manifest_trusts_only_the_extension() {
        let m: serde_json::Value = serde_json::from_str(&host_manifest(r"C:\x\core.exe")).unwrap();
        assert_eq!(m["allowed_origins"], serde_json::json!([ORIGIN]));
        assert_eq!(m["path"], r"C:\x\core.exe");
        assert_eq!(m["type"], "stdio");
    }

    #[test]
    fn wrong_origin_exits_without_reading() {
        assert_eq!(helper("chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/"), 2);
    }
}
