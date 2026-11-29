// Loaded into KWin by the AppVolume OpenDeck plugin, for dials that follow the focused
// application. On each window activation it sends the window's process id and app ids
// over D-Bus. Nothing answers the call: the plugin reads it with `busctl monitor`.
function report(window) {
	if (!window) {
		return;
	}
	callDBus(
		"com.mrbretzel.appvolume.focus",
		"/focus",
		"com.mrbretzel.appvolume.Focus",
		"activated",
		window.pid,
		String(window.resourceClass || ""),
		String(window.desktopFileName || ""),
		String(window.resourceName || "")
	);
}

// Plasma 6 names, then Plasma 5 ones.
(workspace.windowActivated || workspace.clientActivated).connect(report);
report(workspace.activeWindow || workspace.activeClient);
