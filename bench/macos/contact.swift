// Builds a contact sheet: one row per site, one column per setup, each cell the screenshot
// RUN_DIR/<setup>/<site>.png scaled down, with labels. Missing screenshots show as an empty cell.
// Usage: swift bench/macos/contact.swift RUN_DIR OUT.png SETUP... -- SITE...
import AppKit

let args = Array(CommandLine.arguments.dropFirst())
let runDir = args[0], out = args[1]
let sep = args.firstIndex(of: "--")!
let setups = Array(args[2..<sep]), sites = Array(args[(sep + 1)...])

let cellW: CGFloat = 480, cellH: CGFloat = 300, labelW: CGFloat = 120, headerH: CGFloat = 24
let width = labelW + cellW * CGFloat(setups.count)
let height = headerH + cellH * CGFloat(sites.count)

let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(width), pixelsHigh: Int(height),
                           bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                           colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
NSColor.white.setFill()
NSRect(x: 0, y: 0, width: width, height: height).fill()

let font: [NSAttributedString.Key: Any] = [.font: NSFont.boldSystemFont(ofSize: 14), .foregroundColor: NSColor.black]
func label(_ s: String, _ x: CGFloat, _ yTop: CGFloat) {
    (s as NSString).draw(at: NSPoint(x: x + 4, y: height - yTop - 18), withAttributes: font)
}

for (c, setup) in setups.enumerated() {
    label(setup, labelW + cellW * CGFloat(c), 0)
}
for (r, site) in sites.enumerated() {
    let top = headerH + cellH * CGFloat(r)
    label(site, 0, top + cellH / 2 - 9)
    for (c, setup) in setups.enumerated() {
        let rect = NSRect(x: labelW + cellW * CGFloat(c) + 2, y: height - top - cellH + 2,
                          width: cellW - 4, height: cellH - 4)
        NSColor.lightGray.setStroke()
        NSBezierPath(rect: rect).stroke()
        guard let img = NSImage(contentsOfFile: "\(runDir)/\(setup)/\(site).png") else { continue }
        // Fit by width, keep the top of the page.
        let scale = rect.width / img.size.width
        let shownH = min(rect.height, img.size.height * scale)
        let src = NSRect(x: 0, y: img.size.height - shownH / scale, width: img.size.width, height: shownH / scale)
        img.draw(in: NSRect(x: rect.minX, y: rect.maxY - shownH, width: rect.width, height: shownH),
                 from: src, operation: .copy, fraction: 1)
    }
}
NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: out))
print("contact sheet: \(out)")
