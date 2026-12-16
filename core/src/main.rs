//! Coffee Filter core: a local HTTPS ad-blocking proxy.
//!
//! Controlled over stdin/stdout with one JSON object per line, so there is no
//! control port for other programs to poke at. Closing stdin (the GUI exiting
//! or crashing), Windows shutting down, or the user signing out stops the proxy
//! and restores the system proxy settings.

mod apps;
mod ca;
mod config;
mod cosmetic;
mod extension;
mod filter;
mod lists;
mod log;
mod net;
mod pipe;
mod pressure;
mod problems;
mod prune;
mod sysproxy;
mod upstream;
mod userscripts;

use config::Config;
use filter::{Blocker, Shared};
use hudsucker::{
    Proxy,
    rustls::{ClientConfig, crypto::aws_lc_rs},
    tokio_tungstenite::Connector,
};
use hyper_util::client::legacy::connect::HttpConnector;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    sync::{Arc, RwLock, atomic::Ordering},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown},
    sync::oneshot,
    task::{JoinHandle, spawn_blocking},
};
use windows::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, GetLastError},
        System::Threading::CreateMutexW,
    },
    core::{HSTRING, PCWSTR},
};

#[derive(Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Command {
    /// `brief` leaves out the settings lists (see `App::status`), for polling.
    Status {
        #[serde(default)]
        brief: bool,
    },
    Start,
    Stop,
    InstallCert,
    UninstallCert,
    RenewCert,
    UpdateLists,
    SetExclusions { hosts: Vec<String> },
    /// Add one site to the saved exclusions (the blocked page's Exclude button).
    AddExclusion { host: String },
    /// Exclude a program (`path`) or a Microsoft Store app (`package`).
    AddExcludedApp { name: String, path: Option<String>, package: Option<String> },
    /// Stop excluding the app with this path or package family name.
    RemoveExcludedApp { id: String },
    ClearProblems,
    SetList { name: String, enabled: bool },
    AddList { name: String, url: String },
    RemoveList { name: String },
    AddUserscript { url: String },
    SetUserscript { name: String, enabled: bool },
    RemoveUserscript { name: String },
    /// Turn on the live log and get entries newer than `after`.
    Log { after: u64 },
    LogStop,
    /// Turn the detailed log (debug.log) on or off.
    SetDetailedLog { enabled: bool },
    /// Filter this PC's own sites, or leave them alone (the default).
    SetFilterLocalhost { enabled: bool },
}

struct App {
    config:         Config,
    shared:         Arc<Shared>,
    rules:          usize,
    running:        Option<(oneshot::Sender<()>, JoinHandle<()>)>,
    /// Cached: checking the trust store on every status reply would cost a lookup every 2s.
    cert_installed: bool,
    cert_renewal:   Option<&'static str>,
    /// Log entries to send with this reply (the `log` command only).
    reply_log:      Option<Value>,
}

/// A command's result from the downloads that failed along the way.
fn done(errors: Vec<String>) -> Result<(), String> {
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

/// Lowercase, strip `*.` and dots, and reject anything that isn't a plain hostname.
fn normalize_host(host: &str) -> Option<String> {
    let host  = host.trim().trim_start_matches("*.").trim_matches('.').to_ascii_lowercase();
    // A dot is required: "com" alone would exclude every .com site
    let valid = host.contains('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    valid.then_some(host)
}

/// Validate a user-added list: needs a name, an https address (a plain http list could be
/// rewritten in transit to inject rules into every page), and no duplicate.
fn new_list(lists: &[config::FilterList], name: &str, url: &str) -> Result<config::FilterList, String> {
    let name = name.trim().to_string();
    let url  = url.trim().to_string();
    if name.is_empty() || !url.starts_with("https://") {
        return Err("Enter a name and a web address starting with https://".into());
    }
    if lists.iter().any(|l| l.name == name || l.url == url) {
        return Err("That list is already added.".into());
    }
    Ok(config::FilterList { name, url, enabled: true, kind: "custom".into(), trusted: false })
}

/// Listen on 127.0.0.1 with SO_EXCLUSIVEADDRUSE, so no other program can bind the same
/// port alongside us and answer in our place (Windows otherwise allows that with SO_REUSEADDR).
fn bind_exclusive(port: u16) -> io::Result<TcpListener> {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOCKET, SOL_SOCKET, setsockopt};

    let socket = tokio::net::TcpSocket::new_v4()?;
    // SAFETY: a valid socket handle owned by `socket` for the whole call, and a 4-byte option value.
    if unsafe { setsockopt(SOCKET(socket.as_raw_socket() as usize), SOL_SOCKET, SO_EXCLUSIVEADDRUSE, Some(&1i32.to_ne_bytes())) } != 0 {
        return Err(io::Error::last_os_error());
    }
    socket.bind(std::net::SocketAddr::from(([127, 0, 0, 1], port)))?;
    socket.listen(1024)
}

/// How an excluded app is named in commands: its package family name, else its path.
fn app_id(app: &config::ExcludedApp) -> &str {
    app.package.as_deref().or(app.path.as_deref()).unwrap_or("")
}

/// Run blocking work (UAC prompts, DPAPI, file I/O) off the proxy's worker threads.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T, String> {
    spawn_blocking(work).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
}

impl App {
    /// The status sent with every reply. `brief` leaves out the settings lists that only change
    /// when a command changes them (exclusions, excluded_apps, lists, userscripts), so polling
    /// stays small.
    fn status(&self, brief: bool) -> Value {
        self.shared.problems.save_if_changed();
        let mut status = json!({
            "running":        self.running.is_some(),
            "cert_installed": self.cert_installed,
            "cert_renewal":   self.cert_renewal,
            "blocked":        self.shared.blocked.load(Ordering::Relaxed),
            "allowed":        self.shared.allowed.load(Ordering::Relaxed),
            "rules":          self.rules,
            "port":           self.config.port,
            "problems":       self.shared.problems.list(),
            "detailed_log":   self.config.detailed_log,
            "filter_localhost": self.config.filter_localhost,
        });
        if !brief {
            status["exclusions"]    = json!(self.config.exclusions);
            status["excluded_apps"] = json!(self.config.excluded_apps);
            status["lists"]         = json!(self.config.lists);
            status["userscripts"]   = json!(self.config.userscripts);
        }
        status
    }

    fn save(&self) -> Result<(), String> {
        self.config.save().map_err(|e| e.to_string())
    }

    /// Use the exclusions from the next connection on, and save them.
    fn apply_exclusions(&mut self) -> Result<(), String> {
        *self.shared.exclusions.write().unwrap() = self.config.exclusions.clone();
        self.save()
    }

    fn add_exclusion(&mut self, host: String) -> Result<(), String> {
        if !self.config.exclusions.contains(&host) {
            self.config.exclusions.push(host);
            self.config.exclusions.sort();
        }
        self.apply_exclusions()
    }

    /// A request from the Chrome extension: the reply for it, and whether anything changed.
    /// Exclude and include work on the whole site (root domain), or with `only` the tab's address.
    async fn extension_request(&mut self, request: extension::Request) -> (Value, bool) {
        use extension::Request;
        let was_on     = self.running.is_some();
        let was_listed = self.config.exclusions.clone();
        let (result, host) = match request {
            Request::Status { host } => (Ok(()), host),
            Request::SetBlocking { on, host } => (if on { self.start().await } else { self.stop().await }, host),
            Request::Exclude { host, only } => {
                let added = match extension::entry_for(&host, only) {
                    Some(entry) => self.add_exclusion(entry),
                    None => Err("Coffee Filter can't exclude this page.".into()),
                };
                (added, Some(host))
            }
            Request::Include { host, only } => {
                extension::remove_for(&mut self.config.exclusions, &host, only);
                (self.apply_exclusions(), Some(host))
            }
        };
        let changed   = was_on != self.running.is_some() || was_listed != self.config.exclusions;
        let error     = result.err();
        let mut reply = extension::describe(&self.config.exclusions, host.as_deref());
        reply["ok"]             = json!(error.is_none());
        reply["error"]          = json!(error);
        reply["on"]             = json!(self.running.is_some());
        reply["cert_installed"] = json!(self.cert_installed);
        (reply, changed)
    }

    fn refresh_cert(&mut self) {
        self.cert_installed = ca::is_installed().unwrap_or(false);
        self.cert_renewal   = if self.cert_installed { ca::renewal_reason() } else { None };
    }

    /// Install, remove, or renew the certificate (UAC prompts) off the proxy's worker threads,
    /// then look at the trust store again. `refused` is the message when it didn't happen.
    async fn cert_step(&mut self, step: fn() -> io::Result<bool>, refused: &str) -> Result<(), String> {
        let done = blocking(step).await;
        self.refresh_cert();
        if done? { Ok(()) } else { Err(refused.into()) }
    }

    /// Rebuild the engine; returns downloads that failed along the way.
    async fn rebuild(&mut self) -> Vec<String> {
        let built = lists::build_engine(&self.config).await;
        // Swap under the lock, free the old engine after releasing it
        let old = std::mem::replace(&mut *self.shared.engine.write().unwrap(), Arc::new(built.engine));
        drop(old);
        built.prune.log_dropped(&self.shared.trace);
        *self.shared.prune.write().unwrap() = Arc::new(built.prune);
        self.rules = built.rules;
        built.errors
    }

    /// Save the excluded apps and use them from the next connection on.
    fn save_apps(&mut self) -> Result<(), String> {
        *self.shared.apps.write().unwrap() = Arc::new(self.config.excluded_apps.clone());
        self.shared.app_cache.clear();
        self.save()
    }

    /// Reload the enabled userscripts; returns downloads that failed along the way.
    async fn reload_userscripts(&mut self) -> Vec<String> {
        let (scripts, errors) = userscripts::load(&self.config).await;
        *self.shared.userscripts.write().unwrap() = Arc::new(scripts);
        errors
    }

    async fn start(&mut self) -> Result<(), String> {
        if self.running.is_some() {
            return Ok(());
        }
        if !self.cert_installed {
            return Err("Install the certificate first.".into());
        }

        let issuer   = blocking(ca::load_or_create).await?;
        let ca       = ca::LeafAuthority::new(issuer, aws_lc_rs::default_provider(), self.shared.leaves.clone()).map_err(|e| e.to_string())?;
        let listener = bind_exclusive(self.config.port).map_err(|e| format!("Port {} unavailable: {e}", self.config.port))?;
        let (tx, rx) = oneshot::channel();

        // WebSockets: verify sites with Windows' own certificate check, so Coffee Filter accepts
        // and rejects exactly what a browser on this PC would (including work or custom roots)
        let verifier = upstream::windows_verifier().map_err(|e| e.to_string())?;
        let tls      = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        // Pages: Chrome's TLS handshake, so bot protection sees the browser it expects, with
        // Windows checking certificates the same way (see upstream.rs). HTTP/2 when the site
        // supports it (one connection, many requests at once). No Nagle delay on small writes.
        // Public names that resolve to this PC or the home network are refused, so a web page
        // can't use the proxy to reach local devices (DNS rebinding).
        let mut http = HttpConnector::new_with_resolver(net::PublicOnly::default());
        http.enforce_http(false);
        http.set_nodelay(true);
        let https = upstream::connector(http).map_err(|e| e.to_string())?;

        // Idle connections to sites are kept 90 seconds (hyper's default; browsers keep theirs
        // longer), so clicking on after reading a page reuses the connection instead of a new
        // TCP and TLS handshake, and 8 per site at most (browsers open 6 at once to HTTP/1.1
        // sites), so they can't pile up and hold memory (hudsucker's header defaults kept)
        let mut client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new());
        client
            .http1_title_case_headers(true)
            .http1_preserve_header_case(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            // Chrome's HTTP/2 window sizes and header limit, the other half of its fingerprint
            .http2_header_table_size(upstream::H2_HEADER_TABLE)
            .http2_max_frame_size(None)
            .http2_initial_stream_window_size(upstream::H2_STREAM_WINDOW)
            .http2_initial_connection_window_size(upstream::H2_CONNECTION_WINDOW)
            .http2_max_header_list_size(upstream::H2_MAX_HEADER_LIST);

        let proxy = Proxy::builder()
            .with_listener(listener)
            .with_ca(ca)
            .with_http_connector(https)
            .with_websocket_connector(Connector::Rustls(Arc::new(tls)))
            .with_client(client)
            .with_http_handler(Blocker::new(self.shared.clone()))
            .with_graceful_shutdown(async {
                let _ = rx.await;
            })
            .build()
            .map_err(|e| e.to_string())?;

        let handle = tokio::spawn(async move {
            if let Err(e) = proxy.start().await {
                eprintln!("proxy stopped: {e}");
            }
        });

        self.running = Some((tx, handle));
        if let Err(e) = self.publish_pac() {
            // Don't leave a proxy running (and the port taken) that Windows isn't using
            let _ = self.stop().await;
            return Err(format!("Couldn't change the Windows proxy setting: {e}"));
        }
        Ok(())
    }

    /// Serve a new PAC script and point Windows at it. A new address each time, since Windows
    /// keeps using a PAC script it already read from the same one.
    fn publish_pac(&self) -> std::io::Result<()> {
        let pac_path = sysproxy::new_pac_path();
        let script   = sysproxy::pac_script(self.config.port, self.config.filter_localhost);
        *self.shared.pac.write().unwrap() = filter::Pac { path: pac_path.clone(), script };
        sysproxy::enable(self.config.port, &pac_path)
    }

    async fn stop(&mut self) -> Result<(), String> {
        let restored = sysproxy::restore().map_err(|e| e.to_string());
        if let Some((tx, mut handle)) = self.running.take() {
            let _ = tx.send(());
            // Graceful shutdown waits for open connections; don't let one hang stopping
            if tokio::time::timeout(Duration::from_secs(5), &mut handle).await.is_err() {
                handle.abort();
            }
        }
        restored
    }

    async fn run(&mut self, cmd: Command) -> Result<(), String> {
        match cmd {
            Command::Status { .. } => Ok(()),
            Command::Start => self.start().await,
            Command::Stop => self.stop().await,
            Command::InstallCert => self.cert_step(ca::install, "Certificate was not installed.").await,
            Command::UninstallCert => {
                self.stop().await?;
                self.cert_step(ca::uninstall, "Certificate was not removed.").await
            }
            Command::RenewCert => {
                self.stop().await?;
                self.cert_step(ca::renew, "Certificate was not renewed.").await
            }
            Command::UpdateLists => {
                let (mut errors, script_errors) = tokio::join!(lists::download_lists(&self.config), userscripts::download_all(&self.config.userscripts));
                errors.extend(script_errors);
                errors.extend(self.rebuild().await);
                errors.extend(self.reload_userscripts().await);
                done(errors)
            }
            Command::SetExclusions { hosts } => {
                let mut kept: Vec<String> = hosts.iter().filter_map(|h| normalize_host(h)).collect();
                kept.sort();
                kept.dedup();
                let dropped: Vec<&str> = hosts.iter().map(|h| h.trim()).filter(|h| !h.is_empty() && normalize_host(h).is_none()).collect();

                self.config.exclusions = kept;
                self.apply_exclusions()?;
                if dropped.is_empty() {
                    Ok(())
                } else {
                    Err(format!("These aren't site names and weren't saved: {}", dropped.join(", ")))
                }
            }
            Command::AddExclusion { host } => self.add_exclusion(normalize_host(&host).ok_or("That isn't a site name.")?),
            Command::AddExcludedApp { name, path, package } => {
                // One line, at most 100 characters (program descriptions can be anything)
                let name: String = name.lines().next().unwrap_or("").trim().chars().take(100).collect();
                let app = config::ExcludedApp { name, path, package };
                apps::validate(&app)?;
                let id = app_id(&app).to_lowercase();
                if !self.config.excluded_apps.iter().any(|a| app_id(a).to_lowercase() == id) {
                    self.config.excluded_apps.push(app);
                    self.config.excluded_apps.sort_by_key(|a| a.name.to_lowercase());
                }
                self.save_apps()
            }
            Command::RemoveExcludedApp { id } => {
                let id = id.to_lowercase();
                self.config.excluded_apps.retain(|a| app_id(a).to_lowercase() != id);
                self.save_apps()
            }
            Command::ClearProblems => {
                self.shared.problems.clear();
                Ok(())
            }
            Command::SetList { name, enabled } => {
                let list = self.config.lists.iter_mut().find(|l| l.name == name).ok_or("Unknown list.")?;
                list.enabled = enabled;
                self.save()?;
                let errors = self.rebuild().await;
                done(errors)
            }
            Command::AddList { name, url } => {
                let list = new_list(&self.config.lists, &name, &url)?;
                self.config.lists.push(list);
                self.save()?;
                // Rebuild downloads lists that aren't cached yet
                let errors = self.rebuild().await;
                done(errors)
            }
            Command::RemoveList { name } => {
                self.config.lists.retain(|l| l.name != name);
                self.save()?;
                let errors = self.rebuild().await;
                done(errors)
            }
            Command::Log { after } => {
                self.shared.log.set(true);
                self.reply_log = Some(json!(self.shared.log.since(after)));
                Ok(())
            }
            Command::LogStop => {
                self.shared.log.set(false);
                Ok(())
            }
            Command::SetDetailedLog { enabled } => {
                self.config.detailed_log = enabled;
                self.save()?;
                self.shared.trace.set(enabled);
                // Rules that couldn't be used were only noted while the log was on
                self.shared.prune.read().unwrap().log_dropped(&self.shared.trace);
                Ok(())
            }
            Command::SetFilterLocalhost { enabled } => {
                self.config.filter_localhost = enabled;
                self.save()?;
                self.shared.filter_localhost.store(enabled, Ordering::Relaxed);
                if self.running.is_some() {
                    self.publish_pac().map_err(|e| format!("Couldn't change the Windows proxy setting: {e}"))?;
                }
                Ok(())
            }
            Command::AddUserscript { url } => {
                // https only: a script runs inside pages, so it must not be swappable on the way
                let url = url.trim().to_string();
                if !url.starts_with("https://") {
                    return Err("Enter a web address starting with https://".into());
                }
                if self.config.userscripts.iter().any(|s| s.url == url) {
                    return Err("That userscript is already added.".into());
                }
                let client = lists::client().map_err(|e| e.to_string())?;
                let header = userscripts::download(&client, &url).await?;
                if self.config.userscripts.iter().any(|s| s.name == header.name) {
                    userscripts::forget(&url);
                    return Err(format!("A userscript named \"{}\" is already added.", header.name));
                }
                self.config.userscripts.push(config::Userscript { name: header.name, url, enabled: true });
                self.save()?;
                let errors = self.reload_userscripts().await;
                done(errors)
            }
            Command::SetUserscript { name, enabled } => {
                let script = self.config.userscripts.iter_mut().find(|s| s.name == name).ok_or("Unknown userscript.")?;
                script.enabled = enabled;
                self.save()?;
                let errors = self.reload_userscripts().await;
                done(errors)
            }
            Command::RemoveUserscript { name } => {
                if let Some(script) = self.config.userscripts.iter().find(|s| s.name == name) {
                    userscripts::forget(&script.url);
                }
                self.config.userscripts.retain(|s| s.name != name);
                self.save()?;
                let errors = self.reload_userscripts().await;
                done(errors)
            }
        }
    }
}

/// Write one JSON line to the app. A broken pipe is noticed by the command loop's next read.
async fn send(stdout: &mut tokio::io::Stdout, value: &Value) {
    let _ = stdout.write_all(format!("{value}\n").as_bytes()).await;
    let _ = stdout.flush().await;
}

/// Resolves when Windows asks this process to end: Ctrl+C/Break, its console closing,
/// the user signing out, or the PC shutting down. The core runs with a hidden console,
/// so it receives these and can put the proxy settings back first.
async fn windows_ending() {
    let (Ok(mut c), Ok(mut b), Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) = (ctrl_c(), ctrl_break(), ctrl_close(), ctrl_logoff(), ctrl_shutdown()) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = c.recv() => {}
        _ = b.recv() => {}
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
}

/// Names this data folder's mutex and pipe, so a core in another profile (tests) never meets ours.
fn profile_hash() -> String {
    let profile = config::data_dir().map(|d| d.to_string_lossy().to_lowercase()).unwrap_or_default();
    sha1_smol::Sha1::from(profile).digest().to_string()[..16].to_string()
}

fn main() {
    // Chrome started this copy for the extension: one message, then exit, before any of the core starts
    if let Some(origin) = std::env::args().nth(1).filter(|a| a.starts_with("chrome-extension://")) {
        std::process::exit(extension::helper(&origin));
    }
    // Certificate checks wait on Windows (sometimes on the network), so keep enough workers
    // that one slow check never stalls other tabs. Idle workers cost nothing.
    tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("runtime").block_on(run_core());
}

async fn run_core() {
    // One core per data folder: a second one would restore (switch off) the first one's proxy
    let name = HSTRING::from(format!("Local\\CoffeeFilterCore-{}", profile_hash()));
    // SAFETY: plain named-mutex creation; the handle lives until the process exits.
    let _single = unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        println!("{}", json!({ "ok": false, "event": "ready", "error": "Coffee Filter is already running." }));
        return;
    }

    // Every web request waits on this process, so it never runs slowed down
    pressure::keep_fast();

    // Undo a system proxy left behind by a crash before doing anything else
    if let Err(e) = sysproxy::restore() {
        eprintln!("restore failed: {e}");
    }

    // Watch hudsucker's error reports for connections Coffee Filter broke
    let problems = Arc::new(problems::Problems::default());
    {
        use tracing_subscriber::layer::SubscriberExt;
        let subscriber = tracing_subscriber::registry().with(problems::ProblemLayer(problems.clone()));
        let _ = tracing::subscriber::set_global_default(subscriber);
    }

    let (config, warning) = Config::load();
    let built                    = lists::build_engine(&config).await;
    let (scripts, script_errors) = userscripts::load(&config).await;

    // A damaged settings file or downloads that failed on first run are shown in the app
    let problems_at_start: Vec<String> = warning.into_iter().chain(built.errors).chain(script_errors).collect();
    let warning = (!problems_at_start.is_empty()).then(|| problems_at_start.join("\n"));
    let shared = Arc::new(Shared {
        engine:       RwLock::new(Arc::new(built.engine)),
        prune:        RwLock::new(Arc::new(built.prune)),
        pac:          Default::default(),
        generic_path: cosmetic::new_generic_path(),
        exclusions:   RwLock::new(config.exclusions.clone()),
        filter_localhost: config.filter_localhost.into(),
        userscripts:  RwLock::new(Arc::new(scripts)),
        blocked:      Default::default(),
        allowed:      Default::default(),
        log:          Default::default(),
        trace:        Default::default(),
        resolver:     filter::resolver_client().expect("HTTP client"),
        apps:         RwLock::new(Arc::new(config.excluded_apps.clone())),
        app_cache:    Default::default(),
        problems,
        leaves:       ca::LeafCache::new(),
    });
    shared.trace.set(config.detailed_log);
    shared.prune.read().unwrap().log_dropped(&shared.trace);
    pressure::watch_memory(shared.clone());
    let mut app = App { config, shared, rules: built.rules, running: None, cert_installed: false, cert_renewal: None, reply_log: None };
    app.refresh_cert();

    let mut stdout = tokio::io::stdout();
    let mut lines  = BufReader::new(tokio::io::stdin()).lines();
    send(&mut stdout, &json!({ "ok": warning.is_none(), "event": "ready", "error": warning, "status": app.status(false) })).await;

    // Chrome Extension: requests run here, one at a time like the app's
    extension::register();
    let (requests_tx, mut requests) = tokio::sync::mpsc::channel::<pipe::Incoming>(1);
    pipe::serve(requests_tx);

    // Command Loop. A host that just started having problems is announced between replies
    // ({"event":"problem"}), so the app can notify without polling.
    let mut found = app.shared.problems.subscribe();
    let ending    = windows_ending();
    tokio::pin!(ending);
    loop {
        let line = tokio::select! {
            line = lines.next_line() => line,
            Some(problem) = found.recv() => {
                send(&mut stdout, &json!({ "ok": true, "event": "problem", "problem": problem })).await;
                continue;
            }
            Some((request, reply)) = requests.recv() => {
                let (answer, changed) = app.extension_request(request).await;
                let _ = reply.send(answer);
                if changed {
                    send(&mut stdout, &json!({ "ok": true, "event": "changed", "status": app.status(false) })).await;
                }
                continue;
            }
            _ = &mut ending => break,
        };
        let line = match line {
            Ok(Some(line)) => line,
            // A garbled line is answered as an error; only a closed or broken pipe ends the core
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                send(&mut stdout, &json!({ "ok": false, "error": "unreadable command" })).await;
                continue;
            }
            _ => break,
        };

        let mut reply = match serde_json::from_str::<Command>(&line) {
            Ok(cmd) => {
                let brief = matches!(cmd, Command::Status { brief: true });
                match app.run(cmd).await {
                    Ok(()) => json!({ "ok": true, "status": app.status(brief) }),
                    Err(e) => json!({ "ok": false, "error": e, "status": app.status(brief) }),
                }
            }
            Err(e) => json!({ "ok": false, "error": e.to_string() }),
        };
        if let Some(log) = app.reply_log.take() {
            reply["log"] = log;
        }
        send(&mut stdout, &reply).await;
    }

    let _ = app.stop().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_list_validation() {
        let lists = Config::default().lists;
        assert!(new_list(&lists, "Mine", "https://example.com/l.txt").is_ok_and(|l| l.kind == "custom" && l.enabled && !l.trusted));
        assert!(new_list(&lists, "", "https://example.com/l.txt").is_err());
        assert!(new_list(&lists, "Mine", "http://example.com/l.txt").is_err(), "plain http could be tampered with in transit");
        assert!(new_list(&lists, "Mine", "file:///C:/secret.txt").is_err());
        assert!(new_list(&lists, "EasyList", "https://other.com").is_err());
        assert!(new_list(&lists, "Dup", &lists[0].url).is_err());
    }

    #[test]
    fn commands_parse_from_json() {
        assert!(matches!(serde_json::from_str(r#"{"cmd":"start"}"#), Ok(Command::Start)));
        assert!(matches!(serde_json::from_str(r#"{"cmd":"status"}"#), Ok(Command::Status { brief: false })), "full status unless asked");
        assert!(matches!(serde_json::from_str(r#"{"cmd":"status","brief":true}"#), Ok(Command::Status { brief: true })));
        assert!(matches!(serde_json::from_str(r#"{"cmd":"renew_cert"}"#), Ok(Command::RenewCert)));
        assert!(matches!(
            serde_json::from_str(r#"{"cmd":"set_detailed_log","enabled":true}"#),
            Ok(Command::SetDetailedLog { enabled: true })
        ));
        assert!(matches!(
            serde_json::from_str(r#"{"cmd":"set_filter_localhost","enabled":true}"#),
            Ok(Command::SetFilterLocalhost { enabled: true })
        ));
        assert!(matches!(
            serde_json::from_str(r#"{"cmd":"add_list","name":"a","url":"https://a"}"#),
            Ok(Command::AddList { .. })
        ));
        assert!(matches!(
            serde_json::from_str(r#"{"cmd":"set_userscript","name":"a","enabled":false}"#),
            Ok(Command::SetUserscript { .. })
        ));
        // The app sends both fields, the unused one as null, with the tag last
        assert!(matches!(
            serde_json::from_str(r#"{"name":"Store","path":null,"package":"Microsoft.WindowsStore_8wekyb3d8bbwe","cmd":"add_excluded_app"}"#),
            Ok(Command::AddExcludedApp { path: None, package: Some(p), .. }) if p == "Microsoft.WindowsStore_8wekyb3d8bbwe"
        ));
        assert!(serde_json::from_str::<Command>(r#"{"cmd":"rm -rf"}"#).is_err());
    }

    #[tokio::test]
    async fn proxy_port_cannot_be_shared() {
        use std::os::windows::io::AsRawSocket;
        use windows::{
            Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOCKET, SOL_SOCKET, getsockopt},
            core::PSTR,
        };

        let listener = bind_exclusive(0).unwrap();
        let addr     = listener.local_addr().unwrap();
        assert!(addr.ip().is_loopback());

        // SO_EXCLUSIVEADDRUSE is on, read back from Windows
        let mut value = [0u8; 4];
        let mut len   = 4i32;
        // SAFETY: a valid socket owned by `listener`, and a 4-byte buffer with its length.
        let result = unsafe { getsockopt(SOCKET(listener.as_raw_socket() as usize), SOL_SOCKET, SO_EXCLUSIVEADDRUSE, PSTR(value.as_mut_ptr()), &mut len) };
        assert_eq!((result, i32::from_ne_bytes(value)), (0, 1), "another program could bind the port alongside us");

        // And it accepts connections
        let _client = tokio::net::TcpStream::connect(addr).await.unwrap();
        listener.accept().await.unwrap();
    }

    #[test]
    fn normalize_host_rejects_junk() {
        assert_eq!(normalize_host(" *.Bank.com. ").as_deref(), Some("bank.com"));
        assert_eq!(normalize_host("bank.com/path"), None);
        assert_eq!(normalize_host(""), None);
        assert_eq!(normalize_host("com"), None, "a bare top-level name would exclude every site under it");
    }
}
