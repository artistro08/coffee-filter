# Chrome Extension Connection: Design

## Intent

A Chrome extension that controls Coffee Filter from the browser in one click, with no
confirmation box, as long as the extension is installed:

- **Exclude this site**: add the site in the current tab to Coffee Filter's excluded sites.
- **On/off switch**: turn ad blocking on or off, same as the tray switch.

The owner wants this so a broken site can be fixed from where it broke, without opening the
app. The connection must be "secure as hell": nothing but the owner's extension may use it,
and it has to pass review with the project's AI review tools (WinUI, ponytail, Rust).

## Goals

- One click from the extension popup changes Coffee Filter, no dialog.
- Only the Coffee Filter extension can drive it. Web pages, other extensions, other user
  accounts on the PC, and other machines can't.
- No network port is opened. No secret is stored in the extension.
- Built into the existing Rust core exe (`coffee-filter-core.exe`), no extra program.
- Cheap: the helper mode starts fast and uses next to nothing; the running core pays nothing
  until a message arrives.

## Non-Goals

- Edge, Brave, and other Chromium browsers (each needs one more registry entry; later).
- Firefox (different extension format).
- Any other control from the extension (lists, userscripts, logs, excluded apps).
- Starting Coffee Filter from the extension when it isn't running.

## Anti-Goals

- A local web server, WebSocket, or TCP port of any kind.
- A shared secret or token inside the extension.
- Letting a web page trigger any of this (the extension has no content scripts).
- Sending the extension the whole exclusions list or any browsing data it didn't ask about.

## Constraints

- Anything already running as the same Windows user can pretend to be Chrome and launch the
  helper. No local design can stop that; it's out of scope (same as password manager
  extensions). Everything else must be shut out.
- The app is MSIX with registry and file virtualization off, so it can write the real
  `HKCU` key Chrome reads.
- MSIX install folders change with each version, so Chrome must be pointed at a path that
  stays the same across updates.
- The core already owns all settings logic (`App::run` in `core/src/main.rs`); the app owns
  the tray and window. Don't duplicate command logic.
- The project's code style, test rules, and Release Gate apply (see `CLAUDE.md`).

## Approaches

Chrome's **native messaging** carries every option: Chrome starts a registered program and
talks to it over stdin/stdout, and only extension IDs listed in that program's manifest
(`allowed_origins`) may start it.

1. **CoffeeFilter.exe doubles as the helper.** Rejected by the owner.
2. **A separate small Rust helper exe.** Owner picked the Rust helper, but **inside the
   existing core binary**: no new exe, just a new mode of `coffee-filter-core.exe`.
3. **Local web address plus a secret in the extension.** Ruled out: any web page can try
   local addresses, the secret can be read from the extension, and it opens a port.

**Chosen:** option 2 in the core binary.

## Design

### The Path a Click Takes

```
Extension popup
  -> chrome.runtime.sendNativeMessage("<host name>", {...})
  -> Chrome starts coffee-filter-core.exe in helper mode (via the app's execution alias)
  -> helper connects to the running core's private pipe, checks it's really the core
  -> running core checks the helper is really coffee-filter-core.exe, runs the command
  -> running core tells the app something changed ({"event":"changed"}), app refreshes tray
  -> reply flows back the same way, helper exits
```

### Helper Mode (Core Binary)

- `main` becomes a plain `fn main` that checks the arguments **before** starting the tokio
  runtime, the single-instance mutex, proxy restore, or anything else. Chrome starts a native
  host with the caller's origin (`chrome-extension://<id>/`) as the first argument. If that
  argument is present, run helper mode and exit; otherwise build the existing runtime
  (4 workers) and run today's code unchanged.
- Helper mode is synchronous: no tokio, no allocation beyond one message buffer. Steps:
  1. Origin must equal the pinned extension origin exactly, else exit.
  2. Read one Chrome message (4-byte native-endian length, then JSON). Refuse lengths over
     4 KB.
  3. Parse into a closed set of commands (below). Anything else: reply with an error, exit.
  4. Open the pipe; check the server process (`GetNamedPipeServerProcessId`, then its image
     path) is the same exe as the helper (`current_exe`). Mismatch: refuse, exit.
  5. Send the command, read one reply line (size cap, short timeout), write it back to
     Chrome framed, exit.
- One message per launch (`sendNativeMessage`, not a long-lived port).

### Commands the Extension May Send

A closed `enum` with `deny_unknown_fields`; nothing passes through to `Command` directly.

| Message | Does | Reply |
|---|---|---|
| `{"cmd":"status","host":"<site>"}` | nothing | blocking on/off, certificate installed, whether that one site is excluded |
| `{"cmd":"set_blocking","on":true\|false}` | `Start` / `Stop` | same as status |
| `{"cmd":"exclude","host":"<site>"}` | `AddExclusion` | same as status |
| `{"cmd":"include","host":"<site>"}` | remove that exclusion | same as status |

Site names go through the core's existing `normalize_host` (needs a dot, lowercased).
**My call:** an `include` (stop excluding) command, so the popup's button can undo itself;
without it a mis-click can only be undone in the app.

**Owner's rule, root domains:** exclusions also cover subdomains (`on_domain_list`), and the
extension works on whole sites.
- `exclude` adds the tab's **root domain** (the registrable domain: `example.com` for
  `shop.example.com`, `bbc.co.uk` for `www.bbc.co.uk`), which covers every subdomain. Use the
  public suffix list already in the build (`psl`/`addr`, pulled in by adblock); add it as a
  direct dependency at the same version, no new download.
- `status` reports whether any entry covers the tab, and which.
- `include` removes the entry that covers the tab: normally the root domain; if the only
  entry is a subdomain someone added in the app (e.g. `shop.example.com`), it removes that.
  Covered by several (root and a subdomain): remove all of them, so the tab really is
  filtered again.
- The popup's button just reads "Exclude this site" / "Stop excluding this site".
- This rule is **for the extension only**. The app's Exclusions page, the blocked page's
  Exclude button, and `coffee-filter://exclude` links keep working exactly as they do now.
- There's no remove-one-site command today (only `SetExclusions` with the whole list), so the
  core gets a `RemoveExclusion { host }` command.

**My call, remembering on/off:** a change from the extension is remembered like the tray
switch. The `changed` event carries the new blocking state, and the app saves it to
`Settings.BlockingEnabled`.

### Private Pipe (Running Core)

- Name: `\\.\pipe\CoffeeFilter-<profile hash>`, the same hash of the data folder the
  single-instance mutex already uses, so a test core in a temp profile never collides with
  the real one. Access is still limited to the current user's SID by the security descriptor.
- Created with `FILE_FLAG_FIRST_PIPE_INSTANCE` (a squatter makes creation fail instead of
  being trusted), `PIPE_REJECT_REMOTE_CLIENTS`, and a security descriptor that grants access
  to the current user's SID only.
- On each connection: `GetNamedPipeClientProcessId`, open the process with
  `PROCESS_QUERY_LIMITED_INFORMATION`, `QueryFullProcessImageNameW`, and compare to the
  core's own `current_exe` (case-insensitive). The MSIX install folder is write-protected,
  so a matching path means the genuine binary. Mismatch: disconnect without reading.
- One client at a time, one request per connection, size cap and timeout on the read.
- Served from the existing `tokio::select!` loop as one more arm, so commands run through
  the same `App::run` as the app's commands, one at a time, with no new locking.
- After a command that changes something, the core writes `{"event":"changed"}` on stdout.
  The app's `CoreClient` raises it like `ProblemFound`, and the app refreshes its tray,
  flyout, and open window.

### Registering With Chrome (Core, at Startup)

(Planned in the core rather than the app: the core already holds the pinned origin and its
own exe path, and has `winreg`, so the origin lives in one place. Skipped when the core runs
outside the package, as in tests, so tests never touch the real registration.)

- The manifest gets an app execution alias for the core (a second `Application` entry for
  `coffee-filter-core.exe` with no Start menu entry), giving a stable path under
  `%LOCALAPPDATA%\Microsoft\WindowsApps\`.
- At every start, the core writes `%LOCALAPPDATA%\CoffeeFilter\chrome-host.json`:
  host name, description, the alias path, `"type": "stdio"`, and `allowed_origins` with the
  one pinned extension origin. Then it sets
  `HKCU\Software\Google\Chrome\NativeMessagingHosts\<host name>` to that file's path. Only
  rewrite when the contents differ.
- After uninstall the key and file stay behind pointing at a missing alias; Chrome then
  just reports the host as missing. Harmless.

### The Extension

- Lives in `extension/` in this repo. Manifest V3.
- Permissions: `nativeMessaging` and `activeTab` only. No host permissions, no content
  scripts, no background script, no remote code, default extension CSP.
- A `key` in the manifest pins the extension ID during development, so the ID in
  `allowed_origins` stays the same.
- Popup: on open, reads the current tab's address (allowed by `activeTab`), sends `status`
  for its site, and shows:
  - an on/off switch for ad blocking
  - an "Exclude this site" button that becomes "Stop excluding this site" once excluded
  - "Coffee Filter isn't running" when the helper can't reach the pipe, and "Install the
    certificate in Coffee Filter first" when turning on fails for that reason
- Pages with no normal site (`chrome://`, new tab, file pages): button disabled.

### Tests

- Core unit tests: message framing (length cap, short reads), the closed command parser
  (unknown commands, extra fields, bad site names), origin check.
- App-to-core test: a pipe client that isn't `coffee-filter-core.exe` (the test runner) is
  refused; launching the built core in helper mode with the right origin and a framed
  message changes exclusions and blocking and returns the right reply; the wrong origin is
  refused.
- App-to-core test: the `changed` event arrives after a helper command.
- UI test: the tray switch follows a change made through the helper.
- Benchmark: helper mode start-to-exit time, added to `core/benches/hot_paths.rs` or measured
  once and recorded.

### Reviews Before Merge

`/code-review`, `ponytail-review`, `winui:winui-code-review`, and a Rust-focused security
review of the pipe and helper code. Fix what they find, then the full `scripts\test.ps1`.

## Left to the Builder

- Exact host name (e.g. `me.devingreen.coffee_filter`), file names, and popup layout details.
- How the pipe arm is plumbed into the select loop and how the security descriptor is built.
- Exact timeouts and caps within the limits above.

## Decided (Owner)

- **Everyone, through the Chrome Web Store.** Every Coffee Filter install (GitHub and Store
  builds) registers the helper with Chrome. The pinned origin is the Web Store item's ID.
  Creating the Web Store item (a draft is enough) gives that ID and its public key; the
  public key goes in the extension manifest's `key` so a hand-loaded copy during development
  gets the same ID. The public key isn't a secret; no private key is ever in the repo.
  The listing needs the privacy policy (https://devingreen.me/privacy-policy) and the README
  gets a section on the extension. Publishing the listing is the owner's step.
- **The GitHub and Store builds are never installed together.** Both use the same alias,
  host name, `chrome-host.json`, and pipe name; whichever build started last is the one
  Chrome reaches.

## Risks to Check First

- Chrome must be able to start the core through an MSIX execution alias and talk to it over
  stdin/stdout. Prove this with a throwaway spike before building the rest. If it fails, the
  fallback is having the app write the current install path into `chrome-host.json` at every
  start (the path changes per update, and the app rewrites it each launch).
