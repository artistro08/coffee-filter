// The toolbar icon shows whether Coffee Filter is filtering: brown while it is, the same filter in
// white while it isn't (blocking off, or the site is excluded). With a tab, just that tab.
function showFiltering(filtering, tab_id) {
    let prefix  = filtering ? "icons/" : "icons/off-";
    let details = { path: { 16: `${prefix}16.png`, 32: `${prefix}32.png`, 48: `${prefix}48.png`, 128: `${prefix}128.png` } };
    if (tab_id !== undefined) {
        details.tabId = tab_id;
    }
    chrome.action.setIcon(details).catch(() => {});
}

// The site in a tab's address, or null for pages that aren't web sites
function hostOf(url) {
    try {
        let parsed = new URL(url);
        return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed.hostname : null;
    } catch {
        return null;
    }
}
