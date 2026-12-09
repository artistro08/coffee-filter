# Chrome Extension Connection Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Chrome extension (on/off switch, Exclude this site) that drives Coffee Filter in one click through Chrome native messaging, with a helper mode in `coffee-filter-core.exe` and a private, peer-checked named pipe.

**Architecture:** Chrome starts `coffee-filter-core.exe` (through an MSIX execution alias) with the extension's origin as the first argument. That helper mode checks the origin, reads one framed message, connects to the running core's pipe, checks the pipe server is the same exe, forwards one JSON line, and frames the reply back. The running core serves the pipe from its existing `select!` loop, checks the client is the same exe, runs the command through `App`, and announces `{"event":"changed"}` to the app.

**Tech Stack:** Rust (tokio named pipes, `windows` 0.62, `winreg`, `psl`), C# WinUI 3 (.NET 10 AOT), MSIX manifest, Chrome Manifest V3 (plain HTML/CSS/JS).

**Spec:** `docs/superpowers/specs/2026-12-08-chrome-extension-design.md`

## Global Constraints

- **No commits or pushes** unless the owner says so (owner's rule; overrides the usual per-task commit step). Each task ends with a checkpoint instead.
- Before every build you install, bump the **fourth** number of `Identity Version` in `app\Package.appxmanifest` (currently `0.1.19.0`).
- No network port, no secret in the extension, no private key in the repo.
- No new crates beyond `psl` (already in `Cargo.lock` at 2.1.241 through adblock; add it as `psl = "2"`). Enable tokio's `time` feature (no new crate). Add only the `windows` features named below.
- Message size cap: **4096 bytes** in both directions of the helper and on the pipe.
- Pipe name: `\\.\pipe\CoffeeFilter-<16-hex profile hash>`, the same hash the single-instance mutex uses.
- Native host name: `me.devingreen.coffee_filter`. Alias: `coffee-filter-core.exe`.
- Extension permissions: `nativeMessaging`, `activeTab` only.
- Code style per `CLAUDE.md`: 4-space indent (2 in CSS/YAML/JSON), aligned `=`, guard clauses first, US English. Memory note: comments only when they explain a non-obvious why.
- Every change gets a test (core unit, app-to-core, or UI).

## Review Focus

1. **A pipe squatter or a fake core.** Another process creates the pipe name first: the core must fail to serve (not trust it), and the helper must refuse a server whose exe isn't its own. Test in Task 3.
2. **Oversized or truncated messages** from Chrome (length prefix of 4 GB, 2 bytes then EOF): the helper must exit without allocating the claimed size or hanging. Test in Task 2.
3. **Hosts that aren't normal sites** in a tab (`localhost`, `192.168.1.1`, `co.uk`, IDN/punycode, trailing dot): `exclude` must refuse IPs and bare suffixes and never add `co.uk`. Test in Task 2.
4. **The app isn't running** when the popup opens: the helper must answer `{"ok":false,"error":"Coffee Filter isn't running."}` within the timeout, not hang Chrome. Test in Task 4.
5. **A client that connects and never writes** (or a slow core): neither side may hang; the core's pipe task times out and serves the next client. Test in Task 3.

---

### Task 1: Spike: Chrome Starts the Core Through an Execution Alias

Throwaway proof of the riskiest assumption. Keep the manifest change; delete the spike code and test extension afterward.

**Files:**
- Modify: `app/Package.appxmanifest` (second `Application`)
- Scratch only: a temp unpacked extension and host JSON in the session scratchpad

**Interfaces:**
- Produces: alias `%LOCALAPPDATA%\Microsoft\WindowsApps\coffee-filter-core.exe` that starts the packaged core.

- [ ] **Step 1:** Add to `<Applications>`: `<Application Id="Host" Executable="coffee-filter-core.exe" EntryPoint="Windows.FullTrustApplication">` with `uap:VisualElements AppListEntry="none"` (same DisplayName/logos as `App`) and a `uap5:Extension Category="windows.appExecutionAlias"` → `uap5:AppExecutionAlias` → `uap5:ExecutionAlias Alias="coffee-filter-core.exe"`. Check the bundled core sits at the package root (`Link="coffee-filter-core.exe"` in the csproj) .
- [ ] **Step 2:** Temporarily make the core echo: if `args[1]` starts with `chrome-extension://`, read one framed message from stdin and write it back framed, exit 0.
- [ ] **Step 3:** Bump the fourth version number, `scripts\build.ps1`, `scripts\install.ps1`. Confirm the alias exists: `Test-Path "$env:LOCALAPPDATA\Microsoft\WindowsApps\coffee-filter-core.exe"` → `True`.
- [ ] **Step 4:** Load a scratch unpacked MV3 extension (permission `nativeMessaging`) in Chrome; write a scratch host JSON with `path` = the alias and `allowed_origins` = that extension's origin; set `HKCU\Software\Google\Chrome\NativeMessagingHosts\me.devingreen.coffee_filter` to it. From the extension's service worker console run `chrome.runtime.sendNativeMessage("me.devingreen.coffee_filter", {a:1}, console.log)`.
  Expected: `{a: 1}` logged.
- [ ] **Step 5:** If it fails, switch the plan to the spec's fallback (host JSON `path` = the real install path from `current_exe`, rewritten each start) and note it in Task 4. Remove the echo code, the scratch extension, and the scratch registry value.

### Task 2: Protocol, Root Domains, and Helper Mode

**Files:**
- Create: `core/src/extension.rs`
- Modify: `core/src/main.rs` (plain `fn main`, `mod extension;`, `profile_hash()` shared with the mutex)
- Modify: `core/Cargo.toml` (`psl = "2"`, tokio `time`, windows features `Win32_System_Pipes`, `Win32_Storage_FileSystem`, `Win32_Security_Authorization`, `Win32_System_IO`)
- Test: unit tests in `core/src/extension.rs`

**Interfaces:**
- Produces:
  - `pub const ORIGIN: &str` — `"chrome-extension://<id>/"`. Placeholder id `aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa` until Task 7.
  - `pub const HOST_NAME: &str = "me.devingreen.coffee_filter";`
  - `pub const MAX_MESSAGE: usize = 4096;`
  - `pub fn read_message(r: &mut impl Read) -> io::Result<Vec<u8>>` — 4-byte native-endian length; `InvalidData` over `MAX_MESSAGE`; `UnexpectedEof` on short reads.
  - `pub fn write_message(w: &mut impl Write, body: &[u8]) -> io::Result<()>`
  - `#[derive(Deserialize, Serialize)] #[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)] pub enum Request { Status { host: Option<String> }, SetBlocking { on: bool, host: Option<String> }, Exclude { host: String }, Include { host: String } }`
  - `pub fn root_domain(host: &str) -> Option<String>` — `normalize_host`, reject IP addresses, then `psl::domain_str`.
  - `pub fn covering(exclusions: &[String], host: &str) -> Vec<String>` — entries for which `net::on_domain_list(&[entry], host)`.
  - `pub fn helper(origin: &str) -> i32` — the whole helper mode; returns the exit code.
  - in `main.rs`: `fn profile_hash() -> String` (the 16 hex chars), used for both the mutex and `pipe::name()`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn oversized_length_is_refused_without_reading() {
    let mut r = io::Cursor::new(u32::MAX.to_ne_bytes().to_vec());
    assert_eq!(read_message(&mut r).unwrap_err().kind(), io::ErrorKind::InvalidData);
}
#[test] fn short_message_is_eof() {
    let mut bytes = 10u32.to_ne_bytes().to_vec(); bytes.extend(b"ab");
    assert_eq!(read_message(&mut io::Cursor::new(bytes)).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}
#[test] fn framing_round_trips() { /* write_message then read_message == body */ }
#[test] fn unknown_commands_and_fields_are_refused() {
    assert!(serde_json::from_str::<Request>(r#"{"cmd":"set_exclusions","hosts":[]}"#).is_err());
    assert!(serde_json::from_str::<Request>(r#"{"cmd":"exclude","host":"a.com","x":1}"#).is_err());
}
#[test] fn root_domains() {
    assert_eq!(root_domain("shop.example.com").as_deref(), Some("example.com"));
    assert_eq!(root_domain("www.bbc.co.uk").as_deref(), Some("bbc.co.uk"));
    assert_eq!(root_domain("example.com.").as_deref(), Some("example.com"));
    assert_eq!(root_domain("co.uk"), None);
    assert_eq!(root_domain("localhost"), None);
    assert_eq!(root_domain("192.168.1.1"), None);
}
#[test] fn covering_finds_root_and_subdomain_entries() {
    let list = vec!["example.com".into(), "other.com".into(), "shop.example.com".into()];
    assert_eq!(covering(&list, "shop.example.com"), vec!["example.com", "shop.example.com"]);
    assert!(covering(&list, "notexample.com").is_empty());
}
#[test] fn wrong_origin_exits_without_reading() { assert_ne!(helper("chrome-extension://other/"), 0); }
```

- [ ] **Step 2:** `cargo test --release extension` → fails (module missing).
- [ ] **Step 3:** Implement the interfaces above. `main` becomes: if `args().nth(1)` starts with `chrome-extension://`, `std::process::exit(extension::helper(&arg))` before anything else; otherwise build the multi-thread runtime with `worker_threads(4)` and `enable_all()` and `block_on` the old body (renamed `async fn run_core()`). Helper mode is sync and has no tokio. A watchdog thread calls `process::exit(1)` after 5 s. Steps: exact origin match → `read_message(stdin)` → `serde_json::from_slice::<Request>` (on error, reply `{"ok":false,"error":"Unknown request."}`) → `pipe::connect()` (Task 3; until then return `"Coffee Filter isn't running."`) → write the request as one JSON line, read one line of at most `MAX_MESSAGE` → `write_message(stdout, line)`.
- [ ] **Step 4:** `cargo test --release extension` → PASS. `cargo clippy --release --all-targets -- -D warnings` → clean.
- [ ] **Step 5:** Checkpoint (no commit).

### Task 3: Private Pipe With Peer Checks

**Files:**
- Create: `core/src/pipe.rs`
- Test: unit tests in `core/src/pipe.rs`

**Interfaces:**
- Consumes: `profile_hash()`, `MAX_MESSAGE`.
- Produces:
  - `pub fn name() -> String` — `\\.\pipe\CoffeeFilter-{profile_hash()}`.
  - `pub fn first_server() -> io::Result<NamedPipeServer>` — `ServerOptions` with `first_pipe_instance(true)`, `reject_remote_clients(true)`, `max_instances(1)`, created via `create_with_security_attributes_raw` from the SDDL `D:P(A;;GA;;;<current user SID>)` (`ConvertStringSecurityDescriptorToSecurityDescriptorW`, freed with `LocalFree`). Later instances use the same options except `first_pipe_instance`.
  - `pub fn same_exe(pid: u32) -> bool` — `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`, `QueryFullProcessImageNameW`, case-insensitive compare to `std::env::current_exe()`.
  - `pub fn connect() -> io::Result<std::fs::File>` — opens `name()`. `GetNamedPipeServerProcessId` on the handle must pass `same_exe`, else `PermissionDenied`.
  - `pub fn serve(tx: mpsc::Sender<(Request, oneshot::Sender<String>)>)` — a spawned task: accept, `GetNamedPipeClientProcessId` → `same_exe` (else disconnect without reading), read one line of at most `MAX_MESSAGE` within 2 s (`tokio::time::timeout`), parse `Request`, send it to the main loop, write the reply line within 2 s, disconnect, serve the next client. One client at a time. If `first_server()` fails (name taken), log to stderr and don't serve.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test] async fn test_exe_is_refused_by_the_server() {
    // The test binary isn't coffee-filter-core.exe, so the server must hang up unread
    // (set LOCALAPPDATA to a temp dir first so name() is unique)
    // connect raw with tokio ClientOptions, write a status line, expect EOF / broken pipe and no reply line
}
#[tokio::test] async fn squatted_name_means_no_server() {
    // create a plain ServerOptions pipe at name() first, then first_server() must be Err
}
#[test] fn same_exe_matches_only_our_own_binary() {
    assert!(same_exe(std::process::id()));
    let child = std::process::Command::new("cmd.exe").args(["/c", "timeout", "/t", "2"]).spawn().unwrap();
    assert!(!same_exe(child.id()));
}
#[tokio::test] async fn silent_client_times_out_and_next_client_is_served() {
    // with a test-only hook that skips same_exe, one client connects and writes nothing;
    // after 2 s a second client gets a reply
}
```

Note for the implementer: `same_exe` makes the positive path untestable inside `cargo test` (the test exe is the peer on both sides), so put the exe check behind a parameter (`serve_with(tx, check: fn(u32) -> bool)`) that tests set to `|_| true` only for the timeout test; the real path always uses `same_exe`. The end-to-end positive path is tested in Task 4 with the real binary.

- [ ] **Step 2:** `cargo test --release pipe` → fails.
- [ ] **Step 3:** Implement. Wire `pipe::connect()` into `extension::helper`.
- [ ] **Step 4:** `cargo test --release pipe extension` → PASS; clippy clean.
- [ ] **Step 5:** Checkpoint.

### Task 4: Core Runs Extension Requests, Tells the App, Registers With Chrome

**Files:**
- Modify: `core/src/main.rs` (select arm, `App::extension_request`)
- Modify: `core/src/extension.rs` (`register()`, `host_manifest()`)
- Modify: `app/CoreClient.cs` (`Changed` event), `app/App.xaml.cs` (handle it)
- Test: unit tests in `core/src/main.rs`; `tests/CoffeeFilter.Tests/ExtensionTests.cs` (new)

**Interfaces:**
- Consumes: `Request`, `root_domain`, `covering`, `pipe::serve`.
- Produces:
  - `async fn extension_request(&mut self, req: Request) -> (Value, bool)` on `App` — reply `{"ok":bool,"error":string|null,"on":bool,"cert_installed":bool,"excluded":bool}` (`excluded` = `covering` non-empty for the request's host; `false` with no host) and whether anything changed. `SetBlocking` → `start()`/`stop()`; `Exclude` → `root_domain` then the same code path as `AddExclusion`; `Include` → remove every `covering` entry, update `shared.exclusions`, `save()`.
  - stdout event `{"ok":true,"event":"changed","status":<status(false)>}` after a request that changed something.
  - `pub fn host_manifest(exe: &str) -> String` — JSON with `name` = `HOST_NAME`, `description` = `"Coffee Filter"`, `path` = `exe`, `type` = `"stdio"`, `allowed_origins` = `[ORIGIN]`.
  - `pub fn register()` — only when packaged (`GetCurrentPackageFullName` succeeds): write `data_dir()\chrome-host.json` if its contents differ (atomic write helper in `config.rs`), set `HKCU\Software\Google\Chrome\NativeMessagingHosts\me.devingreen.coffee_filter` default value to that path if it differs. `exe` = `%LOCALAPPDATA%\Microsoft\WindowsApps\coffee-filter-core.exe` (or the Task 1 fallback).
  - C#: `public event Action<CoreReply>? Changed;` on `CoreClient`, raised for `Event: "changed"`.

- [ ] **Step 1: Write the failing tests**

Core (`main.rs` tests, using `App` with a temp config as existing tests do):
```rust
// exclude on "shop.example.com" adds "example.com"; reply excluded == true
// include on "shop.example.com" with ["example.com","shop.example.com"] leaves []
// exclude on "192.168.1.1" → ok == false, exclusions unchanged
// status with host None → excluded == false
// host_manifest("C:\\x\\core.exe") parses as JSON with allowed_origins == [ORIGIN] and path == the input
```

App-to-core (`ExtensionTests.cs`, temp `LOCALAPPDATA` profile like `CoreClientTests`):
```csharp
[Fact] public async Task ExcludeFromTheHelperAddsTheRootDomainAndRaisesChanged()
// start core via CoreClient; run core exe with args [ORIGIN, "--parent-window=0"],
// write framed {"cmd":"exclude","host":"shop.example.com"}; read framed reply:
// ok == true, excluded == true; Changed raised with Exclusions containing "example.com"
[Fact] public async Task IncludeRemovesEveryCoveringEntry()
[Fact] public async Task SetBlockingFromTheHelperWithoutACertificateFailsWithTheReason()
// ok == false, error mentions the certificate, on == false
[Fact] public async Task WrongOriginGetsNoReply()
// exit code != 0, stdout empty
[Fact] public async Task HelperWithNoCoreRunningSaysSoQuickly()
// no CoreClient started; reply ok == false, error == "Coffee Filter isn't running.", within 6 s
[Fact] public async Task APipeClientThatIsntTheCoreIsHungUpOn()
// NamedPipeClientStream to \\.\pipe\CoffeeFilter-<hash>, write a status line, read → null
```
The test computes the profile hash the same way the core does (SHA-1 of the lowercased data dir, first 16 hex chars), or reads it from a new `status` field `pipe` if simpler. Prefer the latter: add `"pipe": pipe::name()` to `status(false)`.

- [ ] **Step 2:** Run: `cargo test --release` and `dotnet test tests/CoffeeFilter.Tests --filter ExtensionTests` → fail.
- [ ] **Step 3:** Implement. In `run_core`: call `extension::register()` after the ready line; create the `mpsc` channel, `pipe::serve(tx)`, and add a `select!` arm `Some((req, reply)) = requests.recv()` that calls `extension_request`, sends `reply`, and on change writes the `changed` event. In `App.xaml.cs`: subscribe `core.Changed` next to `ProblemFound`; on the dispatcher: `Settings.BlockingEnabled = reply.Status.Running; Settings.Save(); Publish(reply, showErrors: false, lists: true);`.
- [ ] **Step 4:** Both test commands → PASS; clippy clean.
- [ ] **Step 5:** Checkpoint.

### Task 5: The Extension

**Files:**
- Create: `extension/manifest.json`, `extension/popup.html`, `extension/popup.css`, `extension/popup.js`, `extension/icons/16.png`, `32.png`, `48.png`, `128.png` (from `app\Assets\source\`)

**Interfaces:**
- Consumes: the `Request` JSON and reply shape from Task 4; `HOST_NAME`.

- [ ] **Step 1:** `manifest.json`: `"manifest_version": 3`, `"name": "Coffee Filter"`, `"version"` = the app's three-part version, `"permissions": ["nativeMessaging", "activeTab"]`, `"action": {"default_popup": "popup.html"}`, icons. No `host_permissions`, `content_scripts`, `background`, or `content_security_policy` override. `key` is added in Task 7.
- [ ] **Step 2:** `popup.js` (vanilla, `// Elements` at top with snake_case names, named functions, listeners at bottom, one call on load): read the active tab with `chrome.tabs.query({active: true, currentWindow: true})`; host only for `http:`/`https:` URLs, else `null`. On load send `status`. Switch → `set_blocking`. Button → `exclude` or `include`. Render from each reply: switch state, button text "Exclude this site" / "Stop excluding this site", button disabled with no host. Errors: show `reply.error`; `chrome.runtime.lastError` (host missing) → "Coffee Filter isn't installed or needs to be opened once." Toggle states with CSS classes, never inline styles. Use `textContent`, never `innerHTML`.
- [ ] **Step 3:** `popup.html`: semantic markup, the switch is a real `<input type="checkbox" role="switch">` with a `<label>`, the button a `<button>`. `popup.css`: plain CSS, 2-space indent, custom properties on `:root`, light and dark via `prefers-color-scheme`.
- [ ] **Step 4:** Manual check: load `extension/` unpacked, put its dev origin into `extension::ORIGIN` locally (do not keep), bump version, build, install; open the popup on `https://shop.example.com`-style page: switch toggles the tray; Exclude adds the root domain in the app's Exclusions; Stop excluding removes it; on `chrome://extensions` the button is disabled; with the app quit the popup says it isn't running.
- [ ] **Step 5:** Checkpoint.

### Task 6: UI Test and Docs

**Files:**
- Test: `tests/CoffeeFilter.UITests/ExtensionTests.cs` (new)
- Modify: `README.md` (new "Chrome Extension" section), `CLAUDE.md` (layout entries for `extension.rs`, `pipe.rs`, `extension/`; a Security Invariants line for the pipe and helper)

- [ ] **Step 1: Write the failing UI tests** (installed app):

```csharp
[Fact] public void ChromeRegistrationPointsAtTheAlias()
// HKCU\Software\Google\Chrome\NativeMessagingHosts\me.devingreen.coffee_filter → a file that exists;
// its JSON path == %LOCALAPPDATA%\Microsoft\WindowsApps\coffee-filter-core.exe and that file exists
[Fact] public void TheTraySwitchFollowsTheHelper()
// run the alias with [ORIGIN], send set_blocking the opposite of now; the flyout/tray menu shows the new
// state within 5 s; restore the original state in finally (fail loudly if restoring fails)
```

- [ ] **Step 2:** Run them against the installed build → fail until the build has Tasks 1–5; bump, build, install, run → PASS.
- [ ] **Step 3:** README section, second person, plain: what the extension does, that it only works with Coffee Filter running, that only the official extension can connect, a `>` aside on what it can see (only the current tab's site, when you open it).
- [ ] **Step 4:** Checkpoint.

### Task 7: Pin the Web Store ID (Owner Step First)

- [ ] **Step 1 (owner):** Zip `extension/`, create the item in the Chrome Web Store Developer Dashboard (a draft is enough), and give me the item ID and the public key (Package → View public key). Listing fields: privacy policy `https://devingreen.me/privacy-policy`. Don't publish yet.
- [ ] **Step 2:** Set `ORIGIN` to `chrome-extension://<item id>/`; add `"key": "<public key>"` to `extension/manifest.json`.
- [ ] **Step 3:** Update the test constant(s) that use `ORIGIN`; `cargo test --release`, `dotnet test tests/CoffeeFilter.Tests` → PASS.
- [ ] **Step 4:** Load `extension/` unpacked → its ID equals the item ID; repeat the Task 5 manual check.

### Task 8: Reviews and the Full Gate

- [ ] **Step 1:** Run, fix, and rerun until clean: `/code-review` (high) on the whole change, `ponytail-review`, `winui:winui-code-review` on the app changes, and a Rust security review of `pipe.rs`, `extension.rs`, and the `main.rs` changes (focus: the five Review Focus items, handle and memory safety in the `unsafe` Win32 calls, the SDDL, and DoS by a local client).
- [ ] **Step 2:** `cargo bench` before/after for the existing hot paths (nothing on the hot path should move); time helper mode start-to-exit once (`Measure-Command`) and note it in the final report.
- [ ] **Step 3:** Bump the fourth number, `scripts\build.ps1`, `scripts\install.ps1`, `scripts\test.ps1` (everything, UI included) → all pass.
- [ ] **Step 4:** Report to the owner. Commit/push only when told.
