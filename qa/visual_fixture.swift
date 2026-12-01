import AppKit
import CoreGraphics
import CoreText
import Darwin
import QuartzCore

private struct OfficePanel {
    let x: Int
    let y: Int
    let height: Int
    let speed: Int
    let raster: CGImage

    func draw(in context: CGContext, tick: Int, ratio: CGFloat) {
        let left = CGFloat(x) / ratio
        let top = CGFloat(y) / ratio
        let width = CGFloat(raster.width) / ratio
        let span = CGFloat(raster.height) / ratio
        let visibleHeight = CGFloat(height) / ratio
        let offset = CGFloat(tick * speed % raster.height) / ratio
        context.saveGState()
        context.clip(to: CGRect(x: left, y: top, width: width, height: visibleHeight))
        context.interpolationQuality = .none
        context.translateBy(x: left, y: top - offset + span)
        context.scaleBy(x: 1, y: -1)
        context.draw(raster, in: CGRect(x: 0, y: 0, width: width, height: span))
        if offset + visibleHeight > span {
            context.draw(raster, in: CGRect(x: 0, y: -span, width: width, height: span))
        }
        context.restoreGState()
    }
}

private struct OfficeWorkspace {
    private let panels: [OfficePanel]

    init?(width: Int, height: Int) {
        let left = 428, top = 192, margin = 24, gap = 20
        let usableWidth = width - left - 236
        let editorWidth = usableWidth * 3 / 5
        let sideWidth = usableWidth - editorWidth - gap
        let sideX = left + editorWidth + gap
        let visibleHeight = height - top - margin
        let consoleHeight = visibleHeight * 48 / 100
        guard let code = Self.makeStrip(width: editorWidth, style: .code),
              let console = Self.makeStrip(width: sideWidth, style: .console),
              let report = Self.makeStrip(width: sideWidth, style: .report) else { return nil }
        panels = [
            OfficePanel(x: left, y: top, height: visibleHeight, speed: 3, raster: code),
            OfficePanel(x: sideX, y: top, height: consoleHeight, speed: 5, raster: console),
            OfficePanel(x: sideX, y: top + consoleHeight + gap,
                        height: visibleHeight - consoleHeight - gap, speed: 2, raster: report),
        ]
    }

    func draw(in context: CGContext, tick: Int, ratio: CGFloat) {
        for panel in panels { panel.draw(in: context, tick: tick, ratio: ratio) }
    }

    private enum Style { case code, console, report }

    private static func makeStrip(width: Int, style: Style) -> CGImage? {
        let height = 3072
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                                      bytesPerRow: 0, space: space,
                                      bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return nil }
        let base = CGColor(red: 0.07, green: 0.10, blue: 0.15, alpha: 1)
        let alternate = CGColor(red: 0.11, green: 0.14, blue: 0.20, alpha: 1)
        let text = CGColor(red: 0.86, green: 0.90, blue: 0.96, alpha: 1)
        let dim = CGColor(red: 0.45, green: 0.54, blue: 0.67, alpha: 1)
        let purple = CGColor(red: 0.77, green: 0.66, blue: 0.98, alpha: 1)
        let teal = CGColor(red: 0.30, green: 0.86, blue: 0.74, alpha: 1)
        let amber = CGColor(red: 1, green: 0.76, blue: 0.37, alpha: 1)
        let font = CTFontCreateWithName("Menlo-Regular" as CFString, 23, nil)
        context.textMatrix = .identity

        // Rasterize all text and graphics before the timed draw loop.
        func fill(_ color: CGColor, _ x: Int, _ y: Int, _ w: Int, _ h: Int) {
            context.setFillColor(color)
            context.fill(CGRect(x: x, y: height - y - h, width: w, height: h))
        }
        func line(_ value: String, _ x: Int, _ baseline: Int, _ color: CGColor) {
            let attributed = NSAttributedString(string: value, attributes: [
                NSAttributedString.Key(kCTFontAttributeName as String): font,
                NSAttributedString.Key(kCTForegroundColorAttributeName as String): color,
            ])
            context.textPosition = CGPoint(x: x, y: height - baseline)
            CTLineDraw(CTLineCreateWithAttributedString(attributed as CFAttributedString), context)
        }
        fill(base, 0, 0, width, height)

        switch style {
        case .code:
            let sample = [
                "// Synthetic editor fixture · graphics refresh queue",
                "pub fn publish(source: &Frame, options: &Options) -> RenderResult {",
                "    let mut dirty = Region::new(options.viewport);",
                "    let timestamp = source.capture_time();",
                "    for tile in source.updated_tiles() {",
                "        let bounds = tile.bounds().intersect(options.viewport);",
                "        if !bounds.is_empty() {",
                "            dirty.include(bounds);",
                "            source.copy_pixels(bounds, &mut target);",
                "        }",
                "    }",
                "    let frame = Frame::from_pixels(target, dirty, timestamp);",
                "    queue.publish(frame).map_err(RenderError::Queue)?;",
                "    Ok(RenderResult::Presented)",
                "}",
                "",
            ]
            fill(alternate, 0, 0, 88, height)
            for row in 0..<(height / 32) {
                let item = row % sample.count
                if row % 11 == 4 { fill(alternate, 88, row * 32, width - 88, 32) }
                line(String(format: "%03d", row + 1), 22, row * 32 + 25, dim)
                let color = item == 0 ? teal : [1, 4, 6, 13].contains(item) ? purple : text
                line(sample[item], 113, row * 32 + 25, color)
            }
        case .console:
            let steps = ["compile renderer", "queue input events", "process image patch",
                         "cache text glyphs", "update data view", "render report sheet"]
            for row in 0..<(height / 32) {
                let step = steps[row % steps.count]
                let section = row / steps.count + 1
                let caption = String(format: "CASE-%03d  %5.1f ms  ", section, Double((row * 53) % 1780) / 10)
                if row % steps.count == 0 { fill(alternate, 0, row * 32, width, 32) }
                line(caption + step, 26, row * 32 + 25, text)
                line(row % 17 == 0 ? "NOTE" : "PASS", width - 100, row * 32 + 25, row % 17 == 0 ? amber : teal)
            }
        case .report:
            for section in 0..<6 {
                let top = section * 512
                fill(alternate, 18, top + 12, width - 36, 480)
                line(String(format: "SYNTHETIC REPORT %02d · FRAME ACTIVITY", section + 1), 42, top + 49, text)
                for row in 0..<5 { fill(dim, 48, top + 76 + row * 42, width - 96, 1) }
                for (series, color) in [teal, purple, amber].enumerated() {
                    context.setStrokeColor(color)
                    context.setLineWidth(4)
                    context.beginPath()
                    for point in 0..<27 {
                        let x = 48 + (width - 96) * point / 26
                        let wave = (point * (31 + series * 26) + point * point * 3 + section * 37) % 157
                        let y = height - top - 87 - wave
                        let position = CGPoint(x: x, y: y)
                        if point == 0 { context.move(to: position) } else { context.addLine(to: position) }
                    }
                    context.strokePath()
                }
                for row in 0..<6 {
                    let y = top + 286 + row * 31
                    line(String(format: "ROW %02d    RUN %03d    %4d events", row + 1, section * 6 + row + 1,
                                401 + (section * 163 + row * 67) % 945), 49, y + 22, text)
                    fill(teal, width - 296, y + 11, 81 + (section * 53 + row * 29) % 153, 9)
                }
            }
        }
        return context.makeImage()
    }
}

private struct SmallTextTile {
    static let x = 640, y = 320, width = 592, height = 336
    let nonce: UInt64
    let pixels: Data
    let image: CGImage

    init?(textScale: Int = 1, compareLogicalSizes: Bool = false, darkText: Bool = false) {
        let width = Self.width, height = Self.height
        let nonce = UInt64.random(in: UInt64.min...UInt64.max)
        guard let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                                      bytesPerRow: width, space: CGColorSpaceCreateDeviceGray(),
                                      bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return nil }
        context.setFillColor(gray: 1, alpha: 1)
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        context.setFillColor(gray: 0, alpha: 1)
        for y in [8, height - 16] {
            context.fill(CGRect(x: 8, y: height - y - 8, width: 8, height: 8))
            for bit in 0..<64 {
                let one = nonce & (UInt64(1) << (63 - bit)) != 0
                if one == (y == 8) {
                    context.fill(CGRect(x: 40 + bit * 8, y: height - y - 8, width: 8, height: 8))
                }
            }
        }

        if darkText { context.fill(CGRect(x: 0, y: height - 312, width: width, height: 288)) }

        // Use the built-in macOS monospace font and draw a single reference raster.
        let lines = compareLogicalSizes ? ["fn parse_id() -> u32 {", "  0x01; // l1I| o0O"] :
            ["fn parse_id(input: &[u8]) -> Option<u32> {",
             "    let id = 0x0f1; // l1I| o0O []{}() <>=!?",
             "    (input.len() > 2).then_some(id)"]
        context.setShouldSmoothFonts(false)
        context.textMatrix = .identity
        for (group, logicalSize) in [9, 11, 13, 15].enumerated() {
            let size = logicalSize * textScale
            let font = CTFontCreateWithName("Menlo-Regular" as CFString, CGFloat(size), nil)
            guard (CTFontCopyPostScriptName(font) as String) == "Menlo-Regular" else { return nil }
            for (row, text) in lines.enumerated() {
                let baseline = 24 + group * 72 + (compareLogicalSizes ? 2 : 8) + size + row * (size + (compareLogicalSizes ? 3 : 4))
                let attributed = NSAttributedString(string: text, attributes: [
                    NSAttributedString.Key(kCTFontAttributeName as String): font,
                    NSAttributedString.Key(kCTForegroundColorAttributeName as String): CGColor(gray: darkText ? 1 : 0, alpha: 1),
                ])
                context.textPosition = CGPoint(x: 16, y: height - baseline)
                CTLineDraw(CTLineCreateWithAttributedString(attributed as CFAttributedString), context)
            }
        }
        guard let data = context.data, let raster = context.makeImage() else { return nil }
        self.nonce = nonce
        pixels = Data(bytes: data, count: width * height)
        image = raster
    }

    func draw(in context: CGContext, ratio: CGFloat) {
        let left = CGFloat(Self.x) / ratio, top = CGFloat(Self.y) / ratio
        let width = CGFloat(Self.width) / ratio, height = CGFloat(Self.height) / ratio
        context.saveGState()
        context.interpolationQuality = .none
        context.translateBy(x: left, y: top + height)
        context.scaleBy(x: 1, y: -1)
        context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        context.restoreGState()
    }

    func reportReference() {
        print("ARP_TEXT_REFERENCE \(String(format: "%016llx", nonce)) \(Self.x) \(Self.y) \(Self.width) \(Self.height) \(pixels.base64EncodedString())")
        fflush(stdout)
    }
}

@MainActor
private final class InputWindow: NSWindow {
    override var canBecomeKey: Bool { true }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if let view = contentView as? VisualFixture,
           view.interceptOfficeInput(event) || view.interceptTestShortcut(event, route: "keyEquivalent") {
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

private final class PassiveFixturePanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

@MainActor
private func screenID(_ screen: NSScreen?) -> CGDirectDisplayID? {
    (screen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value
}

@MainActor
private func isolatedVirtualScreen(_ target: CGDirectDisplayID) -> NSScreen? {
    let screens = NSScreen.screens
    let matches = screens.filter { screenID($0) == target }
    guard matches.count == 1, let display = matches.first,
          display.localizedName.caseInsensitiveCompare("Screen Sharing Virtual Display") == .orderedSame,
          CGDisplayIsOnline(target) != 0, CGDisplayIsActive(target) != 0, CGDisplayIsAsleep(target) == 0,
          CGDisplayIsBuiltin(target) == 0, CGDisplayIsInMirrorSet(target) == 0,
          CGDisplayMirrorsDisplay(target) == 0,
          !display.frame.isEmpty else { return nil }
    // An extended virtual desktop must have its own exclusive screen rectangle.
    guard !screens.contains(where: { screenID($0) != target && !$0.frame.intersection(display.frame).isEmpty }) else {
        return nil
    }
    return display
}

@MainActor
private func rejectPlacement(_ reason: String) -> Never {
    print("ARP_NATIVE_VIRTUAL_DISPLAY_REJECTED \(reason)")
    fflush(stdout)
    exit(8)
}

@MainActor
private final class FixturePlacementMonitor: NSObject, NSWindowDelegate {
    private let window: NSWindow
    private let target: CGDirectDisplayID
    private let frame: CGRect
    private let scale: CGFloat
    private let passive: Bool

    init(window: NSWindow, target: CGDirectDisplayID, frame: CGRect, scale: CGFloat, passive: Bool) {
        self.window = window
        self.target = target
        self.frame = frame
        self.scale = scale
        self.passive = passive
    }

    func check() {
        guard let screen = isolatedVirtualScreen(target), screenID(window.screen) == target,
              screen.frame == frame, screen.backingScaleFactor == scale, window.frame == frame else {
            window.orderOut(nil)
            rejectPlacement("window-target-mismatch")
        }
        if passive && (NSApplication.shared.isActive || window.isKeyWindow || window.isMainWindow) {
            window.orderOut(nil)
            rejectPlacement("passive-window-activated")
        }
    }

    @objc func checkNotification(_ notification: Notification) { check() }
    func windowDidChangeScreen(_ notification: Notification) { check() }
    func windowDidMove(_ notification: Notification) { check() }
    func windowDidResize(_ notification: Notification) { check() }
}

private final class OfficeTailMarker: NSView {
    override var isFlipped: Bool { true }
    private let stripe, width, tickWord, drawWord: Int
    private let ratio: CGFloat
    private let nonce: UInt32

    init(stripe: Int, width: Int, ratio: CGFloat, tick: Int, draw: Int, nonce: UInt32) {
        self.stripe = stripe
        self.width = width
        self.ratio = ratio
        tickWord = tick
        drawWord = draw
        self.nonce = nonce
        let y = stripe * 544
        let frame = NSRect(x: 0, y: CGFloat(y) / ratio,
                           width: CGFloat(width) / ratio, height: CGFloat(min(544, 2160 - y)) / ratio)
        super.init(frame: frame)
        wantsLayer = true
    }

    required init?(coder: NSCoder) { return nil }

    override func draw(_ dirtyRect: NSRect) {
        guard let context = NSGraphicsContext.current?.cgContext else { return }
        let y = stripe * 544
        let center = [173, 801, 1269, 1853][stripe] - y
        func tile(_ x: Int, _ localY: Int, _ w: Int, _ h: Int, _ word: UInt32, _ bit: Int) {
            context.setFillColor((word & (UInt32(1) << bit) == 0 ? NSColor.black : NSColor.white).cgColor)
            context.fill(CGRect(x: CGFloat(x) / ratio, y: CGFloat(localY) / ratio,
                                width: CGFloat(w) / ratio, height: CGFloat(h) / ratio))
        }
        let markerOffset = stripe * 540 - y
        let guardWord = nonce ^ (UInt32(stripe + 1) &* 0x9e3779b9) ^ (UInt32(drawWord) << 16 | UInt32(tickWord))
        // Make the changed area large enough to register as a source update,
        // even when only a few bits of the nonce-checked words change.
        tile(512, 318, 192, 96, 0, 0)
        for column in 0..<6 {
            tile(528 + column * 28, 334, 14, 64, 1, 0)
        }
        for bit in 0..<16 {
            tile(32 + bit * 21, markerOffset + 230, 17, 31, UInt32(tickWord), bit)
            tile(32 + bit * 21, markerOffset + 268, 17, 31, UInt32(drawWord), bit)
        }
        for bit in 0..<32 {
            tile(width - 234, center - 128 + 8 * bit, 16, 8, guardWord, bit)
        }
    }
}

private final class VisualFixture: NSView {
    override var isFlipped: Bool { true }
    private var started = CACurrentMediaTime()
    private var tick = 0
    private var drawn = 0
    private var callbackCount = 0
    private var lastCallbackHost: CFTimeInterval? = nil
    private var lastDrawHost: CFTimeInterval? = nil
    private var lastDisplayTimestamp: CFTimeInterval? = nil
    private var lastTargetTimestamp: CFTimeInterval? = nil
    // A one-minute paired capture also includes startup, authentication and trace readback.
    private static let frameTimingLimit = 8192
    private let frameTiming: Bool
    private var officeFrameTimes: [(id: Int, seconds: CFTimeInterval)] = []
    private var frameTimingsTruncated = false
    private let ratio: CGFloat
    private let rowCode: CGPath
    private let office: OfficeWorkspace?
    private let smallText: SmallTextTile?
    private let inputMode: Bool
    private let activeOffice: Bool
    private let seamProbe: Bool
    private let seamWide: Bool
    private let seamTexture: CGImage?
    private var seamMotion = false
    private let presentationNonce: UInt32?
    private let officeNonce = Int(UInt16.random(in: 1...UInt16.max))
    private var officeActions = 0, officeDraw = 0
    private var officeTailBaseSet = false, officeTailShown = false
    private var officeArmedUntil: CFTimeInterval = 0
    private var mouseCount = 0, keyCount = 0
    private var clickX = -1, clickY = -1
    private var dragCount = 0, wheelCount = 0
    private var dragX = -1, dragY = -1, wheelX = -1, wheelY = -1
    private var modifiers = 0, modifierChanges = 0
    private var armedUntil: CFTimeInterval = 0
    private var shortcutCount = 0, shortcutModifiers = 0, shortcutDraw = 0
    private var shortcutCharacter = "-", shortcutRoute = "-"
    override var acceptsFirstResponder: Bool { inputMode || smallText != nil || activeOffice }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { inputMode }

    private var isForegroundKeyWindow: Bool {
        guard let window else { return false }
        return NSApp.isActive && NSWorkspace.shared.frontmostApplication?.processIdentifier == getpid() &&
            window.isVisible && window.isKeyWindow && NSApp.keyWindow === window &&
            window.isOnActiveSpace && window.firstResponder === self
    }

    private var ownsKeyboard: Bool { inputMode && isForegroundKeyWindow }

    private var ownsOfficeKeyboard: Bool {
        guard activeOffice, isForegroundKeyWindow, let window, let display = window.screen,
              display.frame == window.frame,
              display.localizedName.localizedCaseInsensitiveContains("Screen Sharing Virtual Display"),
              let session = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
        return session["CGSSessionScreenIsLocked"] as? Bool != true
    }

    func reportOffice(arm: Bool) {
        let owner = ownsOfficeKeyboard
        let now = CACurrentMediaTime()
        if arm { officeArmedUntil = owner ? now + 0.60 : 0 }
        print("ARP_OFFICE_ACTION \(owner ? 1 : 0) \(now < officeArmedUntil ? 1 : 0) \(officeNonce) \(officeActions) \(officeDraw)")
        fflush(stdout)
    }

    func interceptOfficeInput(_ event: NSEvent) -> Bool {
        guard activeOffice, event.type == .keyDown, event.keyCode == 0x5a else { return false } // F20
        if ownsOfficeKeyboard, CACurrentMediaTime() < officeArmedUntil, !event.isARepeat,
           modifierMask(event.modifierFlags) == 0 {
            officeArmedUntil = 0
            officeActions += 1
            officeDraw = 0
            needsDisplay = true
        }
        return true
    }

    func reportText(reference: Bool) {
        let visible = inputMode ? isForegroundKeyWindow : window?.isVisible == true && window?.isOnActiveSpace == true
        let focused = visible && window?.screen?.frame == window?.frame
        if reference && focused, let smallText {
            smallText.reportReference()
        } else {
            print("ARP_TEXT_FOCUS \(focused ? 1 : 0)")
            fflush(stdout)
        }
    }

    private func modifierMask(_ flags: NSEvent.ModifierFlags) -> Int {
        (flags.contains(.command) ? 1 : 0) | (flags.contains(.control) ? 2 : 0) |
            (flags.contains(.option) ? 4 : 0) | (flags.contains(.shift) ? 8 : 0)
    }

    override func flagsChanged(with event: NSEvent) {
        guard ownsKeyboard else { return }
        modifiers = modifierMask(event.modifierFlags)
        modifierChanges += 1
    }

    func interceptTestShortcut(_ event: NSEvent, route: String) -> Bool {
        let mask = modifierMask(event.modifierFlags)
        guard inputMode, event.type == .keyDown, mask & 3 != 0 else { return false }
        let character = event.charactersIgnoringModifiers?.lowercased()
        // Also consume the ANSI C key if the input source reports a control character.
        guard character == "c" || event.keyCode == 8 else { return false }
        if ownsKeyboard, CACurrentMediaTime() < armedUntil, !event.isARepeat, shortcutCount == 0 {
            armedUntil = 0
            shortcutCount += 1
            shortcutModifiers = mask
            shortcutDraw = 0
            shortcutCharacter = character == "c" ? "c" : "ansi-c"
            shortcutRoute = route
            needsDisplay = true
        }
        return true
    }

    override func mouseDown(with event: NSEvent) {
        guard inputMode else { return }
        let point = convert(event.locationInWindow, from: nil)
        clickX = Int((point.x * ratio).rounded())
        clickY = Int((point.y * ratio).rounded())
        mouseCount += 1
        needsDisplay = true
    }

    override func mouseDragged(with event: NSEvent) {
        guard ownsKeyboard else { return }
        let point = convert(event.locationInWindow, from: nil)
        dragX = Int((point.x * ratio).rounded())
        dragY = Int((point.y * ratio).rounded())
        dragCount += 1
        needsDisplay = true
    }

    override func scrollWheel(with event: NSEvent) {
        guard ownsKeyboard else { return }
        let point = convert(event.locationInWindow, from: nil)
        wheelX = Int((point.x * ratio).rounded())
        wheelY = Int((point.y * ratio).rounded())
        wheelCount += 1
        needsDisplay = true
    }

    func reportMotion() {
        print("ARP_SCALE_MOTION \(dragCount) \(dragX) \(dragY) \(wheelCount) \(wheelX) \(wheelY)")
        fflush(stdout)
    }

    override func keyDown(with event: NSEvent) {
        if interceptOfficeInput(event) { return }
        if interceptTestShortcut(event, route: "keyDown") { return }
        guard inputMode, event.charactersIgnoringModifiers?.lowercased() == "q" else { return }
        keyCount += 1
        needsDisplay = true
    }

    func reportShortcut(arm: Bool) {
        let owner = ownsKeyboard
        let now = CACurrentMediaTime()
        if arm { armedUntil = owner && (modifiers == 1 || modifiers == 2) && shortcutCount == 0 ? now + 0.65 : 0 }
        print("ARP_SHORTCUT \(owner ? 1 : 0) \(now < armedUntil ? 1 : 0) \(modifiers) \(modifierChanges) \(shortcutCount) \(shortcutCharacter) \(shortcutModifiers) \(shortcutDraw) \(shortcutRoute)")
        fflush(stdout)
    }

    func reportInput() {
        print("ARP_INPUT \(window?.isKeyWindow == true ? 1 : 0) \(mouseCount) \(keyCount) \(clickX) \(clickY)")
        fflush(stdout)
    }
    private let palette = [
        NSColor(srgbRed: 0.89, green: 0.14, blue: 0.40, alpha: 1),
        NSColor(srgbRed: 0.14, green: 0.82, blue: 0.48, alpha: 1),
        NSColor(srgbRed: 0.97, green: 0.70, blue: 0.13, alpha: 1),
        NSColor(srgbRed: 0.35, green: 0.17, blue: 0.88, alpha: 1),
    ]

    init(frame: NSRect, ratio: CGFloat, office: OfficeWorkspace?, smallText: SmallTextTile?,
         inputMode: Bool, activeOffice: Bool, seamProbe: Bool, seamWide: Bool,
         presentationGuard: Bool, frameTiming: Bool) {
        self.ratio = ratio
        self.office = office
        self.smallText = smallText
        self.inputMode = inputMode
        self.activeOffice = activeOffice
        self.seamProbe = seamProbe
        self.seamWide = seamWide
        self.frameTiming = frameTiming
        presentationNonce = presentationGuard ? UInt32.random(in: UInt32.min...UInt32.max) : nil
        seamTexture = seamProbe ? Self.makeSeamTexture(width: 512, height: 1024) : nil
        let rows = CGMutablePath()
        let width = Int(frame.width * ratio), height = Int(frame.height * ratio)
        for bit in 0..<12 {
            var firstWhite: Int?
            for y in (seamProbe ? 0 : 50)...height {
                let gray = y ^ (y >> 1)
                if y < height && gray & (1 << bit) != 0 {
                    if firstWhite == nil { firstWhite = y }
                } else if let from = firstWhite {
                    rows.addRect(CGRect(x: CGFloat(width - 216 + bit * 16) / ratio,
                                        y: CGFloat(from) / ratio, width: 14 / ratio,
                                        height: CGFloat(y - from) / ratio))
                    firstWhite = nil
                }
            }
        }
        rowCode = rows
        super.init(frame: frame)
        if frameTiming { officeFrameTimes.reserveCapacity(Self.frameTimingLimit) }
        wantsLayer = true
    }

    required init?(coder: NSCoder) { return nil }

    @objc func refresh() {
        if seamProbe && !seamMotion { return }
        let now = CACurrentMediaTime()
        if office != nil {
            callbackCount += 1
            lastCallbackHost = now - started
        }
        let next = Int((now - started) * 60)
        if next > tick {
            tick = next
            needsDisplay = true
        }
    }

    @available(macOS 14.0, *)
    @objc func refreshFromDisplay(_ link: CADisplayLink) {
        lastDisplayTimestamp = link.timestamp - started
        lastTargetTimestamp = link.targetTimestamp - started
        refresh()
    }

    func setSeamMotion(_ moving: Bool) {
        seamMotion = moving
        needsDisplay = true
        print("ARP_SEAM_MOTION \(moving ? 1 : 0)")
        fflush(stdout)
    }

    func report() {
        let elapsed = Int((CACurrentMediaTime() - started) * 1000)
        print("ARP_NATIVE_SOURCE \(elapsed) \(tick) \(drawn)")
        fflush(stdout)
    }

    func reportPresentationGuard() {
        guard let presentationNonce else { return }
        print("ARP_OFFICE_PRESENTATION_GUARD \(String(format: "%08x", presentationNonce))")
        fflush(stdout)
    }

    func reportTailBase() {
        guard !officeTailBaseSet else { rejectPlacement("office-tail-already-paused") }
        officeTailBaseSet = true
        print("ARP_OFFICE_TAIL_BASE \(drawn & 0xffff) \(tick & 0xffff)")
        fflush(stdout)
    }

    func showTail(stripe: Int) {
        guard officeTailBaseSet, !officeTailShown, let nonce = presentationNonce,
              layer != nil, (0..<4).contains(stripe) else {
            rejectPlacement("office-tail-marker-unavailable")
        }
        officeTailShown = true
        let draw = (drawn + 1) & 0xffff
        let word = (tick + 1) & 0xffff
        let marker = OfficeTailMarker(stripe: stripe, width: Int(bounds.width * ratio), ratio: ratio,
                                      tick: word, draw: draw, nonce: nonce)
        addSubview(marker)
        marker.displayIfNeeded()
        CATransaction.flush()
        print("ARP_OFFICE_TAIL_MARKER \(stripe) \(draw) \(word)")
        fflush(stdout)
    }

    func reportTiming(displayLink: Bool, display: CGDirectDisplayID, includeFrames: Bool) {
        func seconds(_ value: CFTimeInterval?) -> Any {
            if let value, value.isFinite { return value }
            return NSNull()
        }
        let mode = CGDisplayCopyDisplayMode(display)
        let refresh = mode?.refreshRate ?? 0
        var sample: [String: Any] = [
            "scheduler": displayLink ? "display-link" : "timer",
            "elapsedMs": (CACurrentMediaTime() - started) * 1000,
            "nominalTicks": tick,
            "drawCalls": drawn,
            "callbackCount": callbackCount,
            "lastCallbackHostSeconds": seconds(lastCallbackHost),
            "lastDrawHostSeconds": seconds(lastDrawHost),
            "lastDisplayTimestampSeconds": seconds(lastDisplayTimestamp),
            "lastTargetTimestampSeconds": seconds(lastTargetTimestamp),
            "cgModeRefreshHz": seconds(refresh > 0 ? refresh : nil),
            "cgModePixels": mode.map { [$0.pixelWidth, $0.pixelHeight] } ?? []
        ]
        if includeFrames {
            sample["frameTimings"] = officeFrameTimes.map { [$0.id, $0.seconds] as [Any] }
            sample["frameTimingsTruncated"] = frameTimingsTruncated
        }
        let payload = try! JSONSerialization.data(withJSONObject: sample, options: [.sortedKeys])
        print("ARP_NATIVE_SOURCE_TIMING \(String(decoding: payload, as: UTF8.self))")
        fflush(stdout)
    }

    private func fill(_ color: NSColor, _ x: Int, _ y: Int, _ width: Int, _ height: Int) {
        guard let context = NSGraphicsContext.current?.cgContext else { return }
        context.setFillColor(color.cgColor)
        context.fill(CGRect(x: CGFloat(x) / ratio, y: CGFloat(y) / ratio,
                            width: CGFloat(width) / ratio, height: CGFloat(height) / ratio))
    }

    private func drawPresentationGuard(in context: CGContext, width: Int, nonce: UInt32) {
        // Stay inside the unused 20px between the office panels and fine rail.
        let x = width - 234
        let centers = [173, 801, 1269, 1853]
        let marker = (UInt32(drawn & 0xffff) << 16) | UInt32(tick & 0xffff)
        let white = CGMutablePath()
        for (region, center) in centers.enumerated() {
            let top = center - 128
            let word = nonce ^ (UInt32(region + 1) &* 0x9e3779b9) ^ marker
            fill(.black, x, top, 16, 256)
            for bit in 0..<32 where word & (UInt32(1) << bit) != 0 {
                white.addRect(CGRect(x: CGFloat(x)/ratio, y: CGFloat(top + 8*bit)/ratio,
                                     width: 16/ratio, height: 8/ratio))
            }
        }
        context.setFillColor(NSColor.white.cgColor)
        context.addPath(white)
        context.fillPath()
    }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        // Adding the sparse marker subview may invalidate its backing view.
        // Keep all unchanged base pixels and marker IDs identical on repaint.
        if !officeTailBaseSet {
            if office != nil { lastDrawHost = CACurrentMediaTime() - started }
            drawn += 1
        }
        let pixelsWide = Int(bounds.width * ratio)
        let pixelsHigh = Int(bounds.height * ratio)
        if seamProbe, let context = NSGraphicsContext.current?.cgContext {
            drawSeamProbe(context, width: pixelsWide, height: pixelsHigh)
            return
        }
        fill(NSColor(srgbRed: 0.44, green: 0.31, blue: 0.57, alpha: 1), 0, 0, pixelsWide, pixelsHigh)
        fill(NSColor(srgbRed: 0.98, green: 0.02, blue: 0.78, alpha: 1), 0, 0, pixelsWide, 32)
        for (band, size) in [1, 2, 4, 8].enumerated() {
            let left = 32 + band * 128
            fill(.black, left, 64, 110, 100)
            for x in stride(from: 0, to: 110, by: 2 * size) {
                fill(.white, left + x, 64, min(size, 110 - x), 100)
            }
        }
        if let office, let context = NSGraphicsContext.current?.cgContext {
            if frameTiming, !officeTailBaseSet, let seconds = lastDrawHost {
                if officeFrameTimes.count < Self.frameTimingLimit {
                    // Match the 16-bit draw word stamped in the source pixels.
                    officeFrameTimes.append((id: drawn & 0xffff, seconds: seconds))
                } else {
                    frameTimingsTruncated = true
                }
            }
            office.draw(in: context, tick: tick, ratio: ratio)
            if let presentationNonce {
                drawPresentationGuard(in: context, width: pixelsWide, nonce: presentationNonce)
            }
            if activeOffice {
                let row = 192 + (officeActions % 8) * 32
                fill(NSColor(srgbRed: 0.14, green: 0.82, blue: 0.96, alpha: 0.35), 448, row, 1660, 32)
                fill(NSColor(srgbRed: 0.14, green: 0.82, blue: 0.96, alpha: 1), 448, row, 24, 32)
                if officeActions > 0 && officeDraw == 0 { officeDraw = drawn }
                for (column, word) in [officeNonce, officeActions, officeDraw].enumerated() {
                    for bit in 0..<16 {
                        fill(word & (1 << bit) == 0 ? .black : .white,
                             600 + 24 * (16 * column + bit), 128, 24, 24)
                    }
                }
            }
        } else {
            let block = 128
            for x in stride(from: 0, to: pixelsWide, by: block) {
                fill(palette[(tick + x / block) % palette.count], x, pixelsHigh * 2 / 3, block, pixelsHigh / 3)
            }
        }
        for region in 0..<4 {
            let top = region * 540
            for bit in 0..<16 {
                let x = 32 + bit * 21
                fill(tick & (1 << bit) == 0 ? .black : .white, x, top + 230, 17, 31)
                fill(drawn & (1 << bit) == 0 ? .black : .white, x, top + 268, 17, 31)
            }
        }
        fill(.black, pixelsWide - 216, 50, 192, pixelsHigh - 50)
        if let context = NSGraphicsContext.current?.cgContext {
            context.setFillColor(NSColor.white.cgColor)
            context.addPath(rowCode)
            context.fillPath()
            smallText?.draw(in: context, ratio: ratio)
        }
        if inputMode {
            let word = 0xa5 | ((mouseCount & 15) << 8) | ((keyCount & 15) << 12)
            for bit in 0..<16 {
                fill(word & (1 << bit) == 0 ? .black : .white, 600 + 24 * bit, 80, 24, 24)
            }
            let motion = 0x5a | ((dragCount & 15) << 8) | ((wheelCount & 15) << 12)
            for bit in 0..<16 {
                fill(motion & (1 << bit) == 0 ? .black : .white, 600 + 24 * bit, 152, 24, 24)
            }
            if shortcutCount > 0 && shortcutDraw == 0 { shortcutDraw = drawn }
            let event = shortcutCount | (shortcutModifiers << 8) | (shortcutCharacter == "c" ? 1 << 12 : 0)
            for (column, word) in [0xca4d, event, shortcutDraw].enumerated() {
                for bit in 0..<16 {
                    fill(word & (1 << bit) == 0 ? .black : .white, 600 + 24 * (16 * column + bit), 128, 24, 24)
                }
            }
        }
    }

    private static func makeSeamTexture(width: Int, height: Int) -> CGImage? {
        let space = CGColorSpace(name: CGColorSpace.sRGB)!
        guard let context = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                                      bytesPerRow: width * 4, space: space,
                                      bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue) else { return nil }
        let stops = [CGColor(srgbRed: 0.19, green: 0.34, blue: 0.52, alpha: 1),
                     CGColor(srgbRed: 0.41, green: 0.53, blue: 0.36, alpha: 1),
                     CGColor(srgbRed: 0.32, green: 0.24, blue: 0.25, alpha: 1)]
        let gradient = CGGradient(colorsSpace: space, colors: stops as CFArray, locations: [0, 0.45, 1])!
        context.drawLinearGradient(gradient, start: .zero, end: CGPoint(x: width, y: height), options: [])
        var seed: UInt32 = 54321
        func next() -> UInt32 { seed = 1664525 &* seed &+ 1013904223; return seed >> 16 }
        for _ in 0..<5500 {
            let x = Int(next()) % width, y = Int(next()) % height
            let span = 2 + Int(next() % 17)
            let gray = CGFloat(next() % 256) / 255
            context.setFillColor(CGColor(gray: gray, alpha: 0.22))
            context.fillEllipse(in: CGRect(x: x, y: y, width: span, height: span / 2 + 1))
        }
        return context.makeImage()
    }

    private func drawSeamProbe(_ context: CGContext, width: Int, height: Int) {
        let gray = CGColorSpace(name: CGColorSpace.sRGB)!
        let low = CGColor(srgbRed: 0.20, green: 0.20, blue: 0.20, alpha: 1)
        let high = CGColor(srgbRed: 0.80, green: 0.80, blue: 0.80, alpha: 1)
        let gradient = CGGradient(colorsSpace: gray, colors: [low, high] as CFArray, locations: [0, 1])!
        context.drawLinearGradient(gradient, start: .zero, end: CGPoint(x: 0, y: CGFloat(height)/ratio), options: [])
        let tones = [CGColor(srgbRed: 0.08, green: 0.18, blue: 0.36, alpha: 1),
                     CGColor(srgbRed: 0.24, green: 0.58, blue: 0.53, alpha: 1),
                     CGColor(srgbRed: 0.86, green: 0.57, blue: 0.27, alpha: 1)]
        let colorRamp = CGGradient(colorsSpace: gray, colors: tones as CFArray, locations: [0, 0.48, 1])!
        context.saveGState()
        context.clip(to: CGRect(x: CGFloat(width - 370)/ratio, y: 0, width: 144/ratio, height: CGFloat(height)/ratio))
        context.drawLinearGradient(colorRamp, start: .zero, end: CGPoint(x: 0, y: CGFloat(height)/ratio), options: [])
        context.restoreGState()
        if let seamTexture, width / 2 > 1000 {
            context.interpolationQuality = .none
            context.draw(seamTexture, in: CGRect(x: CGFloat(width / 2)/ratio, y: 0,
                                               width: CGFloat(width / 2 - 930)/ratio, height: CGFloat(height)/ratio))
        }
        context.setStrokeColor(CGColor(srgbRed: 1, green: 1, blue: 1, alpha: 1))
        context.setLineWidth(3 / ratio)
        let diagonal = CGFloat(min(width-1200, 1100))
        context.move(to: CGPoint(x: diagonal / ratio, y: 0))
        context.addLine(to: CGPoint(x: (diagonal + CGFloat(height) / 2) / ratio, y: CGFloat(height) / ratio))
        context.strokePath()

        for (i, color) in palette.enumerated() { fill(color, width - 640 + i * 62, 0, 62, height) }
        if seamWide {
            fill(NSColor(displayP3Red: 1, green: 0, blue: 0.94, alpha: 1), width - 390, 0, 16, height)
        }
        if seamMotion { fill(.white, width - 960 + tick % 100, 0, 12, height) }
        fill(NSColor(srgbRed: 0.98, green: 0.02, blue: 0.78, alpha: 1), 0, 0, width - 216, 32)
        fill(.black, width - 216, 0, 216, height)
        context.setFillColor(NSColor.white.cgColor)
        context.addPath(rowCode)
        context.fillPath()
        smallText?.draw(in: context, ratio: ratio)
        for y in stride(from: 80, to: height - 48, by: 80) {
            fill(.black, 24, y, 285, 50)
            for (row, points) in [9, 11, 13].enumerated() {
                let style: [NSAttributedString.Key: Any] = [
                    .font: NSFont(name: "Menlo-Regular", size: CGFloat(points))!, .foregroundColor: NSColor.white,
                ]
                ("g1I| 0O  fn edge(x)" as NSString).draw(at: CGPoint(x: 34 / ratio, y: CGFloat(y + row * 16) / ratio),
                                                        withAttributes: style)
            }
        }
        // Keep the identity check inside the window, clear of the macOS menu bar.
        let markers: [NSColor] = [.magenta, .cyan, .yellow, .yellow, .magenta, .cyan]
        for (i, color) in markers.enumerated() {
            fill(color, 344 + (i % 3) * 32, 112 + (i / 3) * 32, 24, 24)
        }
        // The receiver must observe the transition before timing a static desktop.
        fill(seamMotion ? .white : .black, 440, 112, 24, 24)
        fill(seamMotion ? .black : .white, 440, 144, 24, 24)
    }
}

@MainActor
func runFixture() {
    let arguments = Array(CommandLine.arguments.dropFirst())
    let options = Set(arguments.dropFirst(3))
    guard arguments.count >= 3, options.count == arguments.count - 3,
          options.isSubset(of: ["verified-passive-front", "display-link", "seam-wide-patch",
                                "office-presentation-guard", "office-no-animation", "office-frame-timing",
                                "office-sparse-tail"]),
          let lifetime = Double(arguments[1]), lifetime.isFinite, lifetime > 0,
          let target = UInt32(arguments[2]), target != 0, target != UInt32.max else {
        rejectPlacement("expected-display-id-required")
    }
    let workload = arguments[0]
    let displayLink = options.contains("display-link")
    let verifyPassiveFront = options.contains("verified-passive-front")
    let seamWide = options.contains("seam-wide-patch")
    let presentationGuard = options.contains("office-presentation-guard")
    let noAnimation = options.contains("office-no-animation")
    let frameTiming = options.contains("office-frame-timing")
    let sparseTail = options.contains("office-sparse-tail")
    if (presentationGuard || noAnimation || frameTiming) && (workload != "office" || !verifyPassiveFront) {
        rejectPlacement("presentation-diagnostic-requires-verified-office-panel")
    }
    if sparseTail && (!presentationGuard || !verifyPassiveFront || workload != "office") {
        rejectPlacement("sparse-tail-requires-verified-office-panel")
    }
    if seamWide && (workload != "seam-probe" || !verifyPassiveFront) {
        rejectPlacement("wide-patch-requires-verified-seam-panel")
    }
    if displayLink {
        guard workload == "office" && verifyPassiveFront else {
            rejectPlacement("display-link-requires-verified-office-panel")
        }
        guard #available(macOS 14.0, *) else {
            print("ARP_NATIVE_DISPLAY_LINK_UNAVAILABLE")
            exit(8)
        }
    }
    let app = NSApplication.shared
    guard let display = isolatedVirtualScreen(target) else {
        rejectPlacement("display-identity-or-isolation")
    }
    guard app.setActivationPolicy(.accessory) else {
        rejectPlacement("accessory-policy-unavailable")
    }

    let screen = display.frame
    let ratio = display.backingScaleFactor
    let width = Int(screen.width * ratio)
    let height = Int(screen.height * ratio)
    // The scale probe works at the negotiated window size. The other image probes use 4K.
    let logicalProbe = workload == "scale-probe-logical"
    let scaleProbe = logicalProbe || workload == "scale-probe"
    let seamProbe = workload == "seam-probe"
    guard (width == 3840 && height == 2160) || ((scaleProbe || seamProbe) && width >= 1240 && height >= 660) else {
        print("ARP_NATIVE_VIRTUAL_DISPLAY_WRONG_SIZE \(width) \(height)")
        exit(4)
    }

    // An optional workload name precedes the lifetime.
    let activeOffice = workload == "active-office"
    if activeOffice {
        guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
              session["CGSSessionScreenIsLocked"] as? Bool != true else {
            print("ARP_NATIVE_OFFICE_CACHE_SESSION_LOCKED")
            exit(7)
        }
    }
    let office: OfficeWorkspace?
    if workload == "office" || activeOffice {
        guard let cached = OfficeWorkspace(width: width, height: height) else {
            print("ARP_NATIVE_OFFICE_CACHE_FAILED")
            exit(5)
        }
        office = cached
    } else {
        office = nil
    }

    let inputMode = workload == "input" || scaleProbe
    let textMode = workload == "small-text" || scaleProbe || seamProbe
    let smallText = textMode ? SmallTextTile(textScale: logicalProbe || seamProbe ? Int(ratio) : 1,
                                           compareLogicalSizes: logicalProbe || seamProbe, darkText: seamProbe) : nil
    if textMode && smallText == nil {
        print("ARP_NATIVE_TEXT_CACHE_FAILED")
        exit(6)
    }
    let activate = inputMode || activeOffice
    if activate && verifyPassiveFront { rejectPlacement("passive-front-requires-panel") }
    let previous = activate ? NSWorkspace.shared.frontmostApplication : nil
    let content = NSRect(origin: .zero, size: screen.size)
    let window: NSWindow
    if activate {
        window = InputWindow(contentRect: content, styleMask: [.borderless], backing: .buffered, defer: false, screen: display)
    } else {
        let panel = PassiveFixturePanel(contentRect: content, styleMask: [.borderless, .nonactivatingPanel],
                                        backing: .buffered, defer: false, screen: display)
        panel.isFloatingPanel = false
        panel.hidesOnDeactivate = false
        window = panel
    }
    window.title = "ARP 60 Hz test"
    if noAnimation { window.animationBehavior = .none }
    window.hasShadow = false
    window.ignoresMouseEvents = !inputMode
    window.isMovable = false
    window.collectionBehavior = []
    window.level = .normal
    let view = VisualFixture(frame: content, ratio: ratio,
                             office: office, smallText: smallText, inputMode: inputMode,
                             activeOffice: activeOffice, seamProbe: seamProbe, seamWide: seamWide,
                             presentationGuard: presentationGuard, frameTiming: frameTiming)
    window.contentView = view
    window.setFrame(screen, display: false)
    let placement = FixturePlacementMonitor(window: window, target: target, frame: screen, scale: ratio, passive: !activate)
    placement.check()
    window.delegate = placement
    NotificationCenter.default.addObserver(placement, selector: #selector(FixturePlacementMonitor.checkNotification(_:)),
                                           name: NSApplication.didChangeScreenParametersNotification, object: app)
    if !activate {
        NotificationCenter.default.addObserver(placement, selector: #selector(FixturePlacementMonitor.checkNotification(_:)),
                                               name: NSApplication.didBecomeActiveNotification, object: app)
        if verifyPassiveFront {
            placement.check()
            window.orderFrontRegardless()
        } else {
            window.orderFront(nil)
        }
    }
    if activate {
        app.mainMenu = NSMenu()
        app.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(view)
    }
    placement.check()
    guard window.isVisible, let windowDisplay = screenID(window.screen), windowDisplay == target else {
        window.orderOut(nil)
        rejectPlacement("window-not-ordered-on-target")
    }
    let stopClock: () -> Void
    if displayLink {
        guard #available(macOS 14.0, *) else {
            print("ARP_NATIVE_DISPLAY_LINK_UNAVAILABLE")
            exit(8)
        }
        let link = window.displayLink(target: view, selector: #selector(VisualFixture.refreshFromDisplay(_:)))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 60, preferred: 60)
        link.add(to: .main, forMode: .common)
        stopClock = { link.invalidate() }
    } else {
        let timer = Timer(timeInterval: 1 / 60, target: view, selector: #selector(VisualFixture.refresh), userInfo: nil, repeats: true)
        timer.tolerance = 0
        RunLoop.main.add(timer, forMode: .common)
        stopClock = { timer.invalidate() }
    }

    print("ARP_NATIVE_READY \(width) \(height)")
    let mode = activate ? "input" : "passive"
    print("ARP_NATIVE_AUDIT \(mode) \(target) \(windowDisplay) \(app.isActive ? 1 : 0) \(window.isKeyWindow ? 1 : 0) \(window.isMainWindow ? 1 : 0)")
    if presentationGuard { view.reportPresentationGuard() }
    func reportGeometry() {
        placement.check()
        let id = CGWindowID(window.windowNumber)
        let info = (CGWindowListCopyWindowInfo(.optionIncludingWindow, id) as? [[String: Any]])?.first
        let bounds = info?[kCGWindowBounds as String] as? [String: NSNumber] ?? [:]
        let originX = bounds["X"]?.intValue ?? 0
        let originY = bounds["Y"]?.intValue ?? 0
        let actualWidth = bounds["Width"]?.intValue ?? 0
        let actualHeight = bounds["Height"]?.intValue ?? 0
        let number = window.screen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber
        let onScreen = (info?[kCGWindowIsOnscreen as String] as? Bool).map { $0 ? 1 : 0 } ?? -1
        let session = CGSessionCopyCurrentDictionary() as? [String: Any]
        let locked = (session?["CGSSessionScreenIsLocked"] as? Bool).map { $0 ? 1 : 0 } ?? -1
        print("ARP_NATIVE_GEOMETRY \(number?.intValue ?? -1) \(Int(id)) \(originX) \(originY) \(actualWidth) \(actualHeight) \(onScreen) \(locked) \(window.isOnActiveSpace ? 1 : 0)")
        fflush(stdout)
    }
    reportGeometry()
    @MainActor func finish() {
        stopClock()
        NotificationCenter.default.removeObserver(placement)
        window.delegate = nil
        let ownedFocus = activate && window.isKeyWindow
        window.orderOut(nil)
        if ownedFocus { _ = previous?.activate(options: []) }
        NSApplication.shared.terminate(nil)
    }
    DispatchQueue.global().async {
        while let command = readLine(), command != "done" {
            if command == "sample" {
                DispatchQueue.main.async { view.report() }
            } else if workload == "office" && (command == "sample-timing" || (frameTiming && command == "sample-timing-frames")) {
                DispatchQueue.main.async {
                    placement.check()
                    view.reportTiming(displayLink: displayLink, display: target, includeFrames: command == "sample-timing-frames")
                }
            } else if sparseTail && command == "office-tail-stop" {
                DispatchQueue.main.async {
                    placement.check()
                    stopClock()
                    view.displayIfNeeded()
                    view.reportTailBase()
                }
            } else if sparseTail && command == "office-tail-draw" {
                DispatchQueue.main.async {
                    placement.check()
                    view.showTail(stripe: 2)
                }
            } else if command == "geometry" {
                DispatchQueue.main.async { reportGeometry() }
            } else if command == "scale-screen" && (scaleProbe || seamProbe) {
                DispatchQueue.main.async {
                    placement.check()
                    guard let active = window.screen else { rejectPlacement("window-screen-unavailable") }
                    let backing = active.backingScaleFactor
                    print("ARP_SCALE_SCREEN \(Int(active.frame.width)) \(Int(active.frame.height)) \(backing)")
                    fflush(stdout)
                }
            } else if command == "input" && inputMode {
                DispatchQueue.main.async { view.reportInput() }
            } else if command == "motion" && scaleProbe {
                DispatchQueue.main.async { view.reportMotion() }
            } else if seamProbe && (command == "seam-move" || command == "seam-static") {
                DispatchQueue.main.async { view.setSeamMotion(command == "seam-move") }
            } else if inputMode && (command == "shortcut" || command == "shortcut-arm") {
                DispatchQueue.main.async { view.reportShortcut(arm: command == "shortcut-arm") }
            } else if activeOffice && (command == "office" || command == "office-arm") {
                DispatchQueue.main.async { view.reportOffice(arm: command == "office-arm") }
            } else if textMode && (command == "text-focus" || command == "text-reference") {
                DispatchQueue.main.async { view.reportText(reference: command == "text-reference") }
            }
        }
        DispatchQueue.main.async { finish() }
    }
    DispatchQueue.main.asyncAfter(deadline: .now() + lifetime) { finish() }
    app.run()
}

MainActor.assumeIsolated { runFixture() }
