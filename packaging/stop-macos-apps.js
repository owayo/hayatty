// Run with osascript -l JavaScript. Multiple copies can have the same bundle ID.
ObjC.import("AppKit");

function canonicalPath(url) {
    return ObjC.unwrap(url.URLByResolvingSymlinksInPath.path);
}

function run(paths) {
    const targets = paths.map(path => canonicalPath($.NSURL.fileURLWithPath(path)));
    const running = $.NSRunningApplication.runningApplicationsWithBundleIdentifier("dev.owayo.hayatty");
    const apps = [];
    for (let i = 0; i < running.count; i++) {
        const app = running.objectAtIndex(i);
        const url = app.bundleURL;
        if (!url.isNil() && targets.includes(canonicalPath(url))) {
            apps.push(app);
        }
    }
    function waitForExit(seconds) {
        const deadline = Date.now() + seconds * 1000;
        while (apps.some(app => !app.terminated) && Date.now() < deadline) {
            $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.1));
        }
        return apps.every(app => app.terminated);
    }
    for (const app of apps) app.terminate;
    if (waitForExit(3)) return;
    for (const app of apps) {
        if (!app.terminated) app.forceTerminate;
    }
    if (!waitForExit(3)) throw new Error("Could not stop the running Hayatty app.");
}
