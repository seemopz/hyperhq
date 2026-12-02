// The parts of hyperhq-ui that need no app: refs, the tree's text and key names.

import Foundation

struct Labels {
    var role: String
    var title = ""
    var description = ""
    var identifier = ""
    var placeholder = ""
    var value: String? = nil
    var focused = false
    var enabled = true
}

protocol Element {
    var labels: Labels { get }
    func children() -> [Self]
}

/// Four hex digits over what names an element. Not its value, which changes while it stays the same.
func digits(_ l: Labels) -> String {
    var hash: UInt32 = 2_166_136_261
    for byte in [l.role, l.title, l.description, l.identifier, l.placeholder].joined(separator: "\0").utf8 {
        hash = (hash ^ UInt32(byte)) &* 16_777_619
    }
    return String(format: "%04x", hash & 0xffff)
}

/// `0.1#a3f2`: the index path from the application, and the digits of the element there.
struct Ref {
    let path: [Int]
    let digits: String
}

func parseRef(_ text: String) -> Ref? {
    let parts = text.split(separator: "#", omittingEmptySubsequences: false)
    guard parts.count == 2, parts[1].count == 4, parts[1].allSatisfy(\.isHexDigit) else { return nil }
    var path: [Int] = []
    for step in parts[0].split(separator: ".", omittingEmptySubsequences: false) {
        guard step.allSatisfy(\.isNumber), let index = Int(step) else { return nil }
        path.append(index)
    }
    return Ref(path: path, digits: parts[1].lowercased())
}

/// The element a ref names, or nil when something else (or nothing) is there now.
func resolve<E: Element>(_ app: E, _ ref: String) -> E? {
    guard let ref = parseRef(ref) else { return nil }
    var element = app
    for index in ref.path {
        let children = element.children()
        guard index < children.count else { return nil }
        element = children[index]
    }
    return digits(element.labels) == ref.digits ? element : nil
}

/// Quoted, cut at 80 characters, on one line: an app's text must not look like the tree's own.
func quoted(_ text: String) -> String {
    var out = "\""
    for scalar in text.prefix(80).unicodeScalars {
        switch scalar {
        case "\\": out += "\\\\"
        case "\"": out += "\\\""
        case "\n": out += "\\n"
        default:
            switch scalar.properties.generalCategory {
            case .control, .lineSeparator, .paragraphSeparator:
                out += "\\u{\(String(scalar.value, radix: 16))}"
            default: out.unicodeScalars.append(scalar)
            }
        }
    }
    return out + (text.count > 80 ? "…\"" : "\"")
}

/// `Button "Increment" id="…" value="…" focused`.
func describe(_ l: Labels) -> String {
    var words = [String(l.role.filter { $0.isLetter || $0.isNumber }.prefix(40))]
    if !l.title.isEmpty { words.append(quoted(l.title)) }
    if !l.placeholder.isEmpty { words.append("placeholder=\(quoted(l.placeholder))") }
    if !l.identifier.isEmpty { words.append("id=\(quoted(l.identifier))") }
    if !l.description.isEmpty { words.append("desc=\(quoted(l.description))") }
    if let value = l.value { words.append("value=\(quoted(value))") }
    if l.focused { words.append("focused") }
    if !l.enabled { words.append("disabled") }
    return words.joined(separator: " ")
}

/// The element's role and names, without its state: what a command says it acted on.
func named(_ labels: Labels) -> String {
    var l = labels
    l.value = nil
    l.focused = false
    l.enabled = true
    return describe(l)
}

struct TreeOptions {
    var find: String? = nil
    var depth: Int? = nil
    var menu = false
}

func render<E: Element>(
    _ app: E, _ options: TreeOptions, maxLines: Int = 300, maxElements: Int = 5000
) -> [String] {
    var lines: [String] = []
    var read = 0
    var leftOut = 0
    var stopped = false
    let find = options.find?.lowercased()

    func walk(_ element: E, _ path: [Int]) {
        for (index, child) in element.children().enumerated() {
            if stopped { return }
            if read == maxElements {
                stopped = true
                return
            }
            read += 1
            let l = child.labels
            // Skipped, not removed: the indices stay those of the application.
            if !options.menu && l.role == "MenuBar" { continue }
            let here = path + [index]
            let matches =
                find.map { needle in
                    [l.title, l.placeholder, l.description, l.identifier, l.value ?? ""]
                        .contains { $0.lowercased().contains(needle) }
                } ?? true
            if matches && lines.count < maxLines {
                let ref = here.map(String.init).joined(separator: ".") + "#" + digits(l)
                let padding = String(repeating: " ", count: max(2, 14 - ref.count))
                let indent = String(repeating: "  ", count: path.count)
                lines.append(ref + padding + indent + describe(l))
            } else if matches {
                leftOut += 1
            }
            if options.depth.map({ here.count < $0 }) ?? true { walk(child, here) }
        }
    }
    walk(app, [])

    if lines.isEmpty && !stopped { return [find == nil ? "no windows" : "no element matches"] }
    if leftOut > 0 { lines.append("… \(leftOut) more elements: use --find TEXT or --depth N") }
    if stopped { lines.append("… stopped after \(maxElements) elements: use --depth N") }
    return lines
}

enum Modifier: String {
    case cmd, shift, alt, ctrl
}

// Virtual key codes name positions on a US keyboard, which the VM has.
// shortcut: US layout only, look the codes up in the current layout if a runner gets another.
let keyCodes: [String: UInt16] = [
    "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11,
    "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19, "3": 20, "4": 21,
    "6": 22, "5": 23, "9": 25, "7": 26, "8": 28, "0": 29, "o": 31, "u": 32, "i": 34, "p": 35,
    "l": 37, "j": 38, "k": 40, "n": 45, "m": 46,
    "return": 36, "tab": 48, "delete": 51, "escape": 53,
    "left": 123, "right": 124, "down": 125, "up": 126,
]

/// `cmd+shift+s`
func parseKey(_ combo: String) -> (code: UInt16, modifiers: Set<Modifier>)? {
    var words = combo.split(separator: "+", omittingEmptySubsequences: false).map(String.init)
    guard let key = words.popLast(), let code = keyCodes[key] else { return nil }
    var modifiers: Set<Modifier> = []
    for word in words {
        guard let modifier = Modifier(rawValue: word) else { return nil }
        modifiers.insert(modifier)
    }
    return (code, modifiers)
}
