// hyperhq-ui: lets an agent on a macOS runner read, click and type in apps (`hyperhq ui …`).
//
// It uses the Accessibility API with the grant of "HyperHQ Runner.app", which a run inherits.
// System Events refuses every sandboxed caller. Rust would need `unsafe` for these calls.
// Design: docs/superpowers/specs/2026-12-02-mac-runner-ui-design.md

import AppKit
import ApplicationServices

let usage = """
    usage: hyperhq ui apps
           hyperhq ui tree <app> [--find TEXT] [--depth N] [--menu]
           hyperhq ui click <app> <ref>
           hyperhq ui set <app> <ref> <text>
           hyperhq ui type <app> <text>
           hyperhq ui key <app> <combo>    e.g. return, escape, cmd+s
    <app>: name, bundle id or pid. <ref>: as `tree` prints it, e.g. 0.1#a3f2
    """

func fail(_ message: String, _ code: Int32 = 1) -> Never {
    FileHandle.standardError.write(Data("\(message)\n".utf8))
    exit(code)
}

func wrongUsage() -> Never {
    fail(usage, 2)
}

// MARK: the Accessibility API

/// Set when the app does not answer: every further call would wait for the timeout again.
var unresponsive = false

func attribute(_ element: AXUIElement, _ name: String) -> CFTypeRef? {
    if unresponsive { return nil }
    var value: CFTypeRef?
    let error = AXUIElementCopyAttributeValue(element, name as CFString, &value)
    if error == .cannotComplete { unresponsive = true }
    return error == .success ? value : nil
}

func text(_ value: CFTypeRef?) -> String? {
    guard let value else { return nil }
    if let string = value as? String { return string }
    if CFGetTypeID(value) == CFBooleanGetTypeID() {
        return CFBooleanGetValue((value as! CFBoolean)) ? "true" : "false"
    }
    return (value as? NSNumber)?.stringValue
}

final class AXNode: Element {
    let element: AXUIElement

    init(_ element: AXUIElement) {
        self.element = element
    }

    lazy var labels: Labels = {
        let role = text(attribute(element, kAXRoleAttribute)) ?? "Unknown"
        return Labels(
            role: role.hasPrefix("AX") ? String(role.dropFirst(2)) : role,
            title: text(attribute(element, kAXTitleAttribute)) ?? "",
            description: text(attribute(element, kAXDescriptionAttribute)) ?? "",
            identifier: text(attribute(element, kAXIdentifierAttribute)) ?? "",
            placeholder: text(attribute(element, kAXPlaceholderValueAttribute)) ?? "",
            value: text(attribute(element, kAXValueAttribute)),
            focused: attribute(element, kAXFocusedAttribute) as? Bool ?? false,
            enabled: attribute(element, kAXEnabledAttribute) as? Bool ?? true)
    }()

    func children() -> [AXNode] {
        (attribute(element, kAXChildrenAttribute) as? [AXUIElement] ?? []).map(AXNode.init)
    }
}

// MARK: apps

func running(_ wanted: String) -> NSRunningApplication {
    let all = NSWorkspace.shared.runningApplications
    var found: [NSRunningApplication]
    if let pid = Int32(wanted) {
        found = all.filter { $0.processIdentifier == pid }
    } else {
        found = all.filter { $0.bundleIdentifier == wanted }
        if found.isEmpty {
            found = all.filter { $0.localizedName?.lowercased() == wanted.lowercased() }
        }
    }
    // Helpers in the background often carry the app's name.
    let regular = found.filter { $0.activationPolicy == .regular }
    if !regular.isEmpty { found = regular }
    guard let app = found.first else { fail("no running app \(quoted(wanted)): see `hyperhq ui apps`") }
    guard found.count == 1 else {
        let pids = found.map { String($0.processIdentifier) }.joined(separator: ", ")
        fail("several apps are \(quoted(wanted)): name one by its pid (\(pids))")
    }
    return app
}

func name(_ app: NSRunningApplication) -> String {
    let name = String(quoted(app.localizedName ?? "?").dropFirst().dropLast())
    return "\(name) (\(app.bundleIdentifier ?? "no bundle id"), pid \(app.processIdentifier))"
}

/// The app's element, once the grant is there.
func open(_ app: NSRunningApplication) -> AXNode {
    guard AXIsProcessTrusted() else {
        fail("no Accessibility grant: this only works in a run under HyperHQ Runner.app")
    }
    AXUIElementSetMessagingTimeout(AXUIElementCreateSystemWide(), 5)
    return AXNode(AXUIElementCreateApplication(app.processIdentifier))
}

func checkAnswered(_ app: NSRunningApplication) {
    if unresponsive { fail("\(name(app)) does not answer") }
}

func element(_ app: NSRunningApplication, _ ref: String) -> AXNode {
    let found = resolve(open(app), ref)
    checkAnswered(app)
    guard let found else {
        fail("no element \(ref) any more (the interface changed): run `hyperhq ui tree` again")
    }
    return found
}

func check(_ error: AXError, _ what: String) {
    switch error {
    case .success: return
    case .cannotComplete:
        fail("\(what): the app did not answer within 5 s. It may have acted: check with `hyperhq ui tree`")
    default: fail("\(what) failed (AXError \(error.rawValue))")
    }
}

// MARK: focus and keys

/// A window in the back keeps no keyboard focus.
func bringForward(_ app: NSRunningApplication) {
    AXUIElementSetAttributeValue(open(app).element, kAXFrontmostAttribute as CFString, kCFBooleanTrue)
    usleep(200_000)
}

/// Gives an element the keyboard; false when it takes none.
func focus(_ app: NSRunningApplication, _ node: AXNode) -> Bool {
    var settable: DarwinBoolean = false
    AXUIElementIsAttributeSettable(node.element, kAXFocusedAttribute as CFString, &settable)
    guard settable.boolValue else { return false }
    bringForward(app)
    let error = AXUIElementSetAttributeValue(
        node.element, kAXFocusedAttribute as CFString, kCFBooleanTrue)
    usleep(100_000)
    return error == .success
}

/// Brings the app forward and gives it the key events, whatever else is in front by then.
func send(_ app: NSRunningApplication, _ keys: [(code: UInt16, flags: CGEventFlags, text: String?)]) {
    bringForward(app)
    // A state of its own: keys someone holds down meanwhile do not mix in.
    let source = CGEventSource(stateID: .privateState)
    for key in keys {
        for down in [true, false] {
            guard
                let event = CGEvent(keyboardEventSource: source, virtualKey: key.code, keyDown: down)
            else { fail("macOS made no key event") }
            event.flags = key.flags
            if let text = key.text {
                let units = Array(text.utf16)
                event.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
            }
            event.postToPid(app.processIdentifier)
            usleep(5_000)
        }
    }
    // Delivery is not instant, and the events go with the process.
    usleep(100_000)
}

// MARK: commands

var arguments = Array(CommandLine.arguments.dropFirst())
guard !arguments.isEmpty else { wrongUsage() }
let command = arguments.removeFirst()

switch (command, arguments.count) {
case ("apps", 0):
    for app in NSWorkspace.shared.runningApplications where app.activationPolicy == .regular {
        print(name(app))
    }

case ("tree", 1...):
    let wanted = arguments.removeFirst()
    var options = TreeOptions()
    while !arguments.isEmpty {
        switch arguments.removeFirst() {
        case "--menu": options.menu = true
        case "--find" where !arguments.isEmpty: options.find = arguments.removeFirst()
        case "--depth" where !arguments.isEmpty:
            guard let depth = Int(arguments.removeFirst()), depth > 0 else { wrongUsage() }
            options.depth = depth
        default: wrongUsage()
        }
    }
    let app = running(wanted)
    let lines = render(open(app), options)
    checkAnswered(app)
    print(name(app))
    print(lines.joined(separator: "\n"))

case ("click", 2):
    guard parseRef(arguments[1]) != nil else { wrongUsage() }
    let app = running(arguments[0])
    let node = element(app, arguments[1])
    // The names before the press: the element may be gone afterwards.
    let what = named(node.labels)
    var actions: CFArray?
    AXUIElementCopyActionNames(node.element, &actions)
    let names = actions as? [String] ?? []
    guard names.contains(kAXPressAction) else {
        // A text field has no press: a click on it gives it the keyboard.
        if focus(app, node) {
            print("focused \(what)")
            exit(0)
        }
        let others = names.isEmpty ? "none" : names.joined(separator: ", ")
        fail("\(what) cannot be pressed or focused (its actions: \(others))")
    }
    check(AXUIElementPerformAction(node.element, kAXPressAction as CFString), "press \(what)")
    print("pressed \(what)")

case ("set", 3):
    guard parseRef(arguments[1]) != nil else { wrongUsage() }
    let app = running(arguments[0])
    let node = element(app, arguments[1])
    let what = named(node.labels)
    var settable: DarwinBoolean = false
    AXUIElementIsAttributeSettable(node.element, kAXValueAttribute as CFString, &settable)
    guard settable.boolValue else { fail("the value of \(what) cannot be set") }
    var value: CFTypeRef = arguments[2] as CFString
    if attribute(node.element, kAXValueAttribute) is NSNumber, let number = Double(arguments[2]) {
        value = number as CFNumber
    }
    // A field without the keyboard shows the new value, but a SwiftUI app never takes it over.
    _ = focus(app, node)
    check(AXUIElementSetAttributeValue(node.element, kAXValueAttribute as CFString, value), "set \(what)")
    print("set \(what)")

case ("type", 2):
    let app = running(arguments[0])
    let keys: [(code: UInt16, flags: CGEventFlags, text: String?)] = arguments[1].map {
        character in
        // Apps act on these two keys, not on their characters.
        if character.isNewline { return (keyCodes["return"]!, [], nil) }
        if character == "\t" { return (keyCodes["tab"]!, [], nil) }
        return (0, [], String(character))
    }
    send(app, keys)
    print("sent \(keys.count) characters to \(name(app))")

case ("key", 2):
    guard let key = parseKey(arguments[1]) else { wrongUsage() }
    var flags: CGEventFlags = []
    for modifier in key.modifiers {
        switch modifier {
        case .cmd: flags.insert(.maskCommand)
        case .shift: flags.insert(.maskShift)
        case .alt: flags.insert(.maskAlternate)
        case .ctrl: flags.insert(.maskControl)
        }
    }
    let app = running(arguments[0])
    send(app, [(key.code, flags, nil)])
    print("sent \(arguments[1]) to \(name(app))")

default:
    wrongUsage()
}
