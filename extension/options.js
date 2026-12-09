// Elements
let auto_reload_switch = document.getElementById("auto-reload");

// On unless turned off (kept in the extension's own storage, shared with the popup)
auto_reload_switch.checked = localStorage.getItem("auto_reload") !== "off";

// Bind to Event Listeners
auto_reload_switch.addEventListener("change", () => localStorage.setItem("auto_reload", auto_reload_switch.checked ? "on" : "off"));
