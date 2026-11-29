// "HyperHQ Runner.app": holds the macOS privacy grants and keeps `hyperhq runner` running.
//
// macOS ties the grants to exactly this build (its cdhash) and lets child processes use them. So
// the runner is a child, never exec'd, and can be updated alone. **Any change to this app loses
// both grants**, and the owner has to click them again: raise the version in Info.plist with
// every change, because `hyperhq mac upgrade` replaces the app only when the version differs.
//
//   launcher                                  start the runner, start it again when it ends
//   launcher --status                         print the version and both grants as JSON
//   launcher --request screen|accessibility   ask for one grant (there is one settings window)
//
// Started from a shell, the last two are about the app that shell belongs to, not about this one
// (seen: `screen` was true for a build that never had the grant). Start them through macOS.

import ApplicationServices
import CoreGraphics
import Foundation

var arguments = Array(CommandLine.arguments.dropFirst())

// The stop times are nested: the runner takes up to 15 s (STOP_TIMEOUT), launchd waits 30 s
// (ExitTimeOut).
#if TEST_CHILD
let restartDelay = 0.2
let stopTimeout = 1.0
#else
let restartDelay = 2.0
let stopTimeout = 20.0
#endif

switch arguments.first {
case "--status" where arguments.count == 1:
    let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "?"
    print(
        """
        {"version":"\(version)","screen":\(CGPreflightScreenCaptureAccess()),\
        "accessibility":\(AXIsProcessTrusted())}
        """)
    exit(0)
case "--request" where arguments.count == 2 && arguments[1] == "screen":
    _ = CGRequestScreenCaptureAccess()
    exit(0)
case "--request" where arguments.count == 2 && arguments[1] == "accessibility":
    let prompt = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
    _ = AXIsProcessTrustedWithOptions([prompt: true] as CFDictionary)
    exit(0)
default:
    break
}

#if TEST_CHILD
let runner = arguments.first?.hasPrefix("/") == true ? arguments.removeFirst() : ""
#else
// Root-owned, so a run cannot replace what gets the grants. Nothing can choose another one.
let runner = "/usr/local/hyperhq/bin/hyperhq"
#endif

guard arguments.isEmpty else {
    FileHandle.standardError.write(
        Data("usage: launcher [--status | --request screen|accessibility]\n".utf8))
    exit(2)
}

func log(_ message: String) {
    FileHandle.standardError.write(Data("launcher: \(message)\n".utf8))
}

// Nothing from this process's own environment: `open --env HOME=…` would start a second runner
// with a run's own settings below the app that has the grants.
guard let user = getpwuid(getuid()) else {
    log("no such user: \(getuid())")
    exit(1)
}
let environment = [
    "HOME": String(cString: user.pointee.pw_dir),
    "USER": String(cString: user.pointee.pw_name),
    "LOGNAME": String(cString: user.pointee.pw_name),
    "PATH": "/usr/bin:/bin:/usr/sbin:/sbin",
]

// Everything below runs on the main queue.
var child: Process?
var stopping = false

func start() {
    if stopping { return }
    let p = Process()
    p.executableURL = URL(fileURLWithPath: runner)
    // The runner stops by itself when this process is no longer its parent.
    p.arguments = ["runner", "--launcher-pid", String(getpid())]
    p.environment = environment
    p.terminationHandler = { ended in
        DispatchQueue.main.async {
            if stopping { exit(0) }
            log("the runner ended (status \(ended.terminationStatus)), starting it again")
            child = nil
            DispatchQueue.main.asyncAfter(deadline: .now() + restartDelay, execute: start)
        }
    }
    do {
        try p.run()
        child = p
    } catch {
        log("starting \(runner): \(error.localizedDescription)")
        DispatchQueue.main.asyncAfter(deadline: .now() + restartDelay, execute: start)
    }
}

func stop() {
    if stopping { return }
    stopping = true
    guard let pid = child?.processIdentifier else { exit(0) }
    kill(pid, SIGTERM)
    DispatchQueue.main.asyncAfter(deadline: .now() + stopTimeout) {
        log("the runner did not stop in time, killing it")
        kill(pid, SIGKILL)  // terminationHandler exits
    }
}

let signals = [SIGTERM, SIGINT].map { number in
    signal(number, SIG_IGN)  // the source below gets it instead
    let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
    source.setEventHandler(handler: stop)
    source.resume()
    return source
}
DispatchQueue.main.async(execute: start)
withExtendedLifetime(signals) { dispatchMain() }
