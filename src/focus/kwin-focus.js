// Loaded into KWin by the AppVolume OpenDeck plugin. It sends over D-Bus the window that
// becomes active (its process id and app ids), and the open windows with their title, so
// that a dial can follow the focused app and show an app's window title and icon. Nothing
// answers the calls: the plugin reads them with `busctl monitor`.
var SERVICE = "com.mrbretzel.appvolume.focus";
var PATH = "/focus";
var INTERFACE = "com.mrbretzel.appvolume.Focus";

function activated(window) {
	if (!window) {
		return;
	}
	callDBus(SERVICE, PATH, INTERFACE, "activated",
		window.pid,
		String(window.resourceClass || ""),
		String(window.desktopFileName || ""),
		String(window.resourceName || ""));
}

function describe(window) {
	if (!window || !window.normalWindow) {
		return;
	}
	callDBus(SERVICE, PATH, INTERFACE, "window",
		window.pid,
		String(window.internalId),
		String(window.caption || ""),
		String(window.resourceClass || ""),
		String(window.desktopFileName || ""));
}

function watch(window) {
	if (!window) {
		return;
	}
	describe(window);
	window.captionChanged.connect(function () {
		describe(window);
	});
}

// Plasma 6 names, then Plasma 5 ones.
(workspace.windowActivated || workspace.clientActivated).connect(activated);
(workspace.windowAdded || workspace.clientAdded).connect(watch);
(workspace.windowRemoved || workspace.clientRemoved).connect(function (window) {
	if (window) {
		callDBus(SERVICE, PATH, INTERFACE, "closed", String(window.internalId));
	}
});
var windows = workspace.windowList ? workspace.windowList() : workspace.clientList();
for (var i = 0; i < windows.length; i++) {
	watch(windows[i]);
}
activated(workspace.activeWindow || workspace.activeClient);
