const watch = (object, signals, callback) => {
    for (const name of signals) {
        if (object[name]) object[name].connect(callback);
    }
};

// KWin can report layer-shell surfaces as normal windows.
const tracked = window => (window.normalWindow || window.dialog)
    && window.resourceClass !== "yuki" && !(window.skipTaskbar && window.skipPager);
const rect = ({x, y, width, height}) => ({x, y, width, height});

function publish() {
    const desktopFor = output => output && workspace.currentDesktopForScreen
        ? workspace.currentDesktopForScreen(output)
        : workspace.currentDesktop;
    const active = workspace.activeWindow;
    const outputs = Array.from(workspace.screens, output => {
        const area = workspace.clientArea(KWin.MaximizeArea, output, desktopFor(output));
        return {
            name: output.name,
            rect: rect(output.geometry),
            area: rect(area),
            scale: output.devicePixelRatio ?? output.scale ?? 1,
            fullscreen: !!active && active.fullScreen && active.output === output,
        };
    });
    const windows = Array.from(workspace.stackingOrder).filter(tracked).map(window => ({
        id: String(window.internalId),
        rect: rect(window.frameGeometry),
        output: window.output ? window.output.name : "",
        z: window.stackingOrder,
        fullscreen: window.fullScreen,
        visible: !window.minimized && !window.hidden && !workspace.showingDesktop
            && (window.onAllDesktops || Array.from(window.desktops).includes(desktopFor(window.output)))
            && (!window.activities.length || Array.from(window.activities).includes(workspace.currentActivity)),
        workspace: Array.from(window.desktops, desktop => desktop.id).join(","),
        class: window.resourceClass,
    }));
    callDBus(YUKI_BUS, "/org/yuki/Windows", "org.yuki.Windows", "Update",
        JSON.stringify({outputs, windows}));
}

function watchWindow(window) {
    watch(window, [
        "frameGeometryChanged", "outputChanged", "fullScreenChanged", "minimizedChanged",
        "hiddenChanged", "desktopsChanged", "activitiesChanged", "stackingOrderChanged",
        "windowClassChanged",
    ], publish);
}

function watchOutputs() {
    for (const output of workspace.screens) {
        if (watchedOutputs.has(output)) continue;
        watchedOutputs.add(output);
        watch(output, ["geometryChanged", "scaleChanged"], publish);
    }
    publish();
}

const watchedOutputs = new WeakSet();
for (const window of workspace.windowList()) watchWindow(window);
workspace.windowAdded.connect(window => {
    watchWindow(window);
    publish();
});
watch(workspace, [
    "windowRemoved", "windowActivated", "currentDesktopChanged", "currentActivityChanged",
    "showingDesktopChanged", "virtualScreenGeometryChanged",
], publish);
workspace.screensChanged.connect(watchOutputs);
watchOutputs();
