importScripts("icon.js");

// The app's helper (same as popup.js)
const HOST = "me.devingreen.coffee_filter";

// Each tab's last answer ({ host, filtering }), so loading another page on the same site
// doesn't ask the app again, and the site each tab's newest question was about
let last_shown = new Map();
let asked_for  = new Map();

// Ask the app about this tab's site and set its icon; a change from the tray or the window
// shows the next time you switch tabs or windows
function refreshTab(tab) {
    if (!tab || tab.id === undefined) {
        return;
    }
    let host = hostOf(tab.url);
    asked_for.set(tab.id, host);
    chrome.runtime.sendNativeMessage(HOST, { cmd: "status", host: host }, (reply) => {
        // The tab moved on to another site while the app was answering: a newer answer is coming
        if (asked_for.get(tab.id) !== host) {
            return;
        }
        if (chrome.runtime.lastError || typeof reply?.on !== "boolean") {
            forgetTab(tab.id);
            showFiltering(false, tab.id);
            return;
        }
        let filtering = reply.on && !reply.excluded && host !== null;
        last_shown.set(tab.id, { host: host, filtering: filtering });
        showFiltering(filtering, tab.id);
        showFiltering(reply.on);
    });
}

async function refreshActiveTab() {
    let [tab] = await chrome.tabs.query({ active: true, lastFocusedWindow: true });
    refreshTab(tab);
}

// Chrome puts a tab's own icon back to the default when a new page commits, which can land
// after "loading", so set it again on "complete" too (from the saved answer; no app call)
function onTabUpdated(tab_id, change, tab) {
    if (!change.status && !change.url) {
        return;
    }
    let host = hostOf(tab.url);
    let last = last_shown.get(tab_id);
    if (last && last.host === host) {
        showFiltering(last.filtering, tab_id);
        return;
    }
    // Already asked about this site; the answer sets the icon
    if (asked_for.get(tab_id) === host) {
        return;
    }
    refreshTab(tab);
}

function forgetTab(tab_id) {
    last_shown.delete(tab_id);
    asked_for.delete(tab_id);
}

// Bind to Event Listeners
chrome.runtime.onStartup.addListener(refreshActiveTab);
chrome.runtime.onInstalled.addListener(refreshActiveTab);
chrome.tabs.onActivated.addListener(({ tabId }) => chrome.tabs.get(tabId).then(refreshTab, () => {}));
chrome.tabs.onUpdated.addListener(onTabUpdated);
chrome.tabs.onRemoved.addListener(forgetTab);
// A preloaded page can swap in as a new tab
chrome.tabs.onReplaced.addListener((added_id, removed_id) => {
    forgetTab(removed_id);
    chrome.tabs.get(added_id).then(refreshTab, () => {});
});
chrome.runtime.onMessage.addListener((message, sender) => {
    if (message?.changed && sender.id === chrome.runtime.id) {
        last_shown.clear();
        asked_for.clear();
    }
});
chrome.windows.onFocusChanged.addListener((window_id) => {
    if (window_id !== chrome.windows.WINDOW_ID_NONE) {
        refreshActiveTab();
    }
});
