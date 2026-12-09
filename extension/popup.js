// The Coffee Filter app's helper (registered with Chrome by the app)
const HOST = "me.devingreen.coffee_filter";

// Elements
let blocking_switch = document.getElementById("blocking");
let exclude_button  = document.getElementById("exclude");
let only_button     = document.getElementById("exclude-only");
let reload_button   = document.getElementById("reload");
let site_text       = document.getElementById("site");
let address_text    = document.getElementById("address");
let message_text    = document.getElementById("message");

// The site in the current tab (null on pages that aren't web sites), and the last state the app reported
let current_tab  = null;
let current_host  = null;
let site          = null;
let site_excluded = false;
let host_excluded = false;
let blocking_on   = false;

function showMessage(text, is_error) {
    message_text.textContent = text || "";
    message_text.classList.toggle("is-error", Boolean(is_error));
}

// Controls show only what the app reported; until it does, they stay off
function render(reply) {
    if (typeof reply.on !== "boolean") {
        blocking_switch.checked = blocking_on;
        showMessage(reply.error, true);
        return;
    }
    blocking_on              = reply.on;
    site                     = reply.site;
    site_excluded            = reply.site_excluded;
    host_excluded            = reply.host_excluded;
    blocking_switch.disabled = false;
    blocking_switch.checked  = blocking_on;
    showFiltering(blocking_on && !reply.excluded && current_host !== null, current_tab.id);

    // The whole site (root domain) is the main choice; a subdomain can be excluded on its own
    site_text.textContent      = site ?? current_host ?? "This page isn't a web site.";
    exclude_button.disabled    = site === null;
    exclude_button.textContent = site === null ? "Exclude this site" : site_excluded ? `Stop excluding ${site}` : `Exclude ${site}`;
    exclude_button.classList.toggle("is-excluded", site_excluded);

    let on_subdomain         = site !== null && current_host !== site;
    address_text.textContent = on_subdomain ? current_host : "";
    address_text.classList.toggle("is-hidden", !on_subdomain);
    only_button.disabled     = false;
    only_button.textContent  = host_excluded ? "Stop excluding this subdomain" : "Exclude only this subdomain";
    only_button.classList.toggle("is-hidden", !on_subdomain || site_excluded);

    showMessage(reply.ok ? "" : reply.error, !reply.ok);
}

// The page only picks up the change on its next load: reload it now (the default), or offer to
function afterChange() {
    if (current_host === null) {
        return;
    }
    if (localStorage.getItem("auto_reload") !== "off") {
        reloadPage();
        return;
    }
    reload_button.classList.remove("is-hidden");
}

function reloadPage() {
    chrome.tabs.reload(current_tab.id);
    window.close();
}

function send(request) {
    blocking_switch.disabled = true;
    exclude_button.disabled  = true;
    only_button.disabled     = true;

    chrome.runtime.sendNativeMessage(HOST, request, (reply) => {
        let error = chrome.runtime.lastError?.message;
        if (error || !reply) {
            let missing = /not found|forbidden/i.test(error || "");
            render({ ok: false, error: missing ? "Coffee Filter isn't installed, or needs to be opened once." : "Coffee Filter didn't answer. Try again." });
            return;
        }
        render(reply);
        if (reply.ok && request.cmd !== "status") {
            // Every tab's saved answer may be out of date now
            chrome.runtime.sendMessage({ changed: true }).catch(() => {});
            afterChange();
        }
    });
}

async function load() {
    [current_tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    current_host  = hostOf(current_tab.url);
    send({ cmd: "status", host: current_host });
}

// Bind to Event Listeners
blocking_switch.addEventListener("change", () => send({ cmd: "set_blocking", on: blocking_switch.checked, host: current_host }));
exclude_button.addEventListener("click", () => send({ cmd: site_excluded ? "include" : "exclude", host: current_host }));
only_button.addEventListener("click", () => send({ cmd: host_excluded ? "include" : "exclude", host: current_host, only: true }));
reload_button.addEventListener("click", reloadPage);

load();
