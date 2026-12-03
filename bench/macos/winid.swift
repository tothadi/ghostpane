// Prints the window number of the first on-screen, normal-layer window owned by a process, for
// `screencapture -l <id>` (captures only that window, never the whole screen).
// Usage: swift bench/macos/winid.swift PID
import CoreGraphics

let pid = Int32(CommandLine.arguments[1])!
let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as! [[String: Any]]
for w in list where (w[kCGWindowOwnerPID as String] as? Int32) == pid && (w[kCGWindowLayer as String] as? Int) == 0 {
    print(w[kCGWindowNumber as String]!)
    break
}
