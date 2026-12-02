// Checks core.swift on a made-up tree, without the Accessibility API and without any app.
// Built and run by crates/hyperhq/tests/ui.rs.

import Foundation

var failures = 0

func check<T: Equatable>(_ got: T, _ want: T, _ what: String, line: Int = #line) {
    if got != want {
        print("line \(line): \(what)\n  got:  \(got)\n  want: \(want)")
        failures += 1
    }
}

final class Fake: Element {
    let labels: Labels
    let inner: [Fake]
    init(_ labels: Labels, _ inner: [Fake] = []) {
        self.labels = labels
        self.inner = inner
    }
    func children() -> [Fake] { inner }
}

let button = Labels(role: "Button", title: "Increment")
let field = Labels(role: "TextField", title: "Name", value: "a\nb", focused: true)
let app = Fake(
    Labels(role: "Application", title: "Counter"),
    [
        Fake(
            Labels(role: "Window", title: "Counter"),
            [
                Fake(Labels(role: "StaticText", value: "14")),
                Fake(button),
                Fake(field),
            ]),
        Fake(Labels(role: "MenuBar"), [Fake(Labels(role: "MenuBarItem", title: "File"))]),
    ])

// Refs: stable for the same labels, whatever the value.
var changed = button
changed.value = "9"
changed.focused = true
check(digits(changed), digits(button), "value and focus are not part of a ref")
check(digits(button).count, 4, "four hex digits")
var renamed = button
renamed.title = "Reset"
check(digits(renamed) == digits(button), false, "another title, another ref")

let ref = "0.1#\(digits(button))"
check(resolve(app, ref)?.labels.title, "Increment", "a ref finds its element")
check(resolve(app, "0.2#\(digits(button))") == nil, true, "another element there: nothing")
check(resolve(app, "0.9#\(digits(button))") == nil, true, "no element there: nothing")
for bad in ["", "0.1", "#abcd", "a#abcd", "0..1#abcd", "0.1#abc", "0.-1#abcd", "0.1#abcd#"] {
    check(parseRef(bad) == nil, true, "not a ref: \(bad)")
}

// The tree: windows only unless the menu is asked for, values on one line.
let tree = render(app, TreeOptions())
check(tree.count, 4, "window and its three elements: \(tree)")
check(tree[0].hasPrefix("0#\(digits(app.inner[0].labels))"), true, tree[0])
check(tree[0].hasSuffix(" Window \"Counter\""), true, tree[0])
check(tree[1].hasSuffix("   StaticText value=\"14\""), true, tree[1])
check(tree[2].hasPrefix(ref), true, tree[2])
check(tree[3].hasSuffix(" TextField \"Name\" value=\"a\\nb\" focused"), true, tree[3])
check(render(app, TreeOptions(menu: true)).count, 6, "with the menu bar")
check(render(app, TreeOptions(depth: 1)).count, 1, "depth 1: the windows")

// What an app puts into a label cannot forge a line.
let forged = Fake(
    Labels(role: "Application"),
    [Fake(Labels(role: "Window", title: "a\r\n0#0000 Button \"x\"\u{1b}[2J\u{2028}"))])
let line = render(forged, TreeOptions())
check(line.count, 1, "one element")
check(line[0].unicodeScalars.contains { $0.value < 32 || $0.value == 0x2028 }, false, line[0])

// Long values are cut.
let long = Fake(
    Labels(role: "Application"),
    [Fake(Labels(role: "Window", value: String(repeating: "x", count: 500)))])
check(render(long, TreeOptions())[0].hasSuffix("value=\"\(String(repeating: "x", count: 80))…\""), true, "cut at 80")

// --find: title, description, identifier and value, whatever the case.
check(render(app, TreeOptions(find: "increMENT")).count, 1, "by title")
check(render(app, TreeOptions(find: "14")).count, 1, "by value")
let hidden = Fake(
    Labels(role: "Application"),
    [Fake(Labels(role: "Window", description: "main panel", identifier: "root-view"))])
check(render(hidden, TreeOptions(find: "panel")).count, 1, "by description")
check(render(hidden, TreeOptions(find: "root-")).count, 1, "by identifier")
check(render(app, TreeOptions(find: "nothing here")), ["no element matches"], "no match")

// The placeholder is often the only name a text field has.
let first = Labels(role: "TextField", placeholder: "Name", value: "")
let second = Labels(role: "TextField", placeholder: "Other", value: "")
check(digits(first) == digits(second), false, "the placeholder is part of a ref")
check(describe(first), "TextField placeholder=\"Name\" value=\"\"", "shown")
let form = Fake(Labels(role: "Application"), [Fake(first), Fake(second)])
check(render(form, TreeOptions(find: "oth")).count, 1, "found by placeholder")

// What a command says it acted on: the names only, the state may be gone by then.
check(
    named(Labels(role: "TextField", title: "T", value: "old", focused: true, enabled: false)),
    "TextField \"T\"", "no value and no state")

// Limits.
let wide = Fake(
    Labels(role: "Application"),
    (0..<10).map { Fake(Labels(role: "Window", title: "w\($0)")) })
let cut = render(wide, TreeOptions(), maxLines: 3)
check(cut.count, 4, "three lines and a note")
check(cut[3], "… 7 more elements: use --find TEXT or --depth N", "the note")
let stopped = render(wide, TreeOptions(), maxElements: 4)
check(stopped.count, 5, "four elements and a note")
check(stopped[4], "… stopped after 4 elements: use --depth N", "the note")

// Keys.
check(parseKey("return")?.code, 36, "return")
check(parseKey("cmd+s")?.code, 1, "s")
check(parseKey("cmd+s")?.modifiers, [.cmd], "cmd")
check(parseKey("ctrl+alt+shift+cmd+9")?.modifiers, [.cmd, .shift, .alt, .ctrl], "all four")
for bad in ["", "cmd", "cmd+", "+s", "hyper+s", "f13", "ab", "S+cmd"] {
    check(parseKey(bad) == nil, true, "not a key: \(bad)")
}

if failures > 0 {
    print("\(failures) failed")
    exit(1)
}
print("ok")
