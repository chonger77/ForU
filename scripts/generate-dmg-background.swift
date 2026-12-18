#!/usr/bin/env swift
// 生成 DMG  Finder 窗口背景图。
//
// 用法：
//   swift scripts/generate-dmg-background.swift <输出路径>
//
// 不依赖第三方库，只用 macOS 自带的 AppKit / CoreGraphics。
// 输出尺寸 660x420，与 build-dmg.sh 里 Finder 窗口的 bounds 对应。

import AppKit
import CoreGraphics

let args = CommandLine.arguments
guard args.count >= 2 else {
    FileHandle.standardError.write("用法: swift generate-dmg-background.swift <输出路径>\n".data(using: .utf8)!)
    exit(2)
}
let outputPath = args[1]

let width = 660
let height = 420

guard let bitmap = NSBitmapImageRep(
    bitmapDataPlanes: nil,
    pixelsWide: width,
    pixelsHigh: height,
    bitsPerSample: 8,
    samplesPerPixel: 4,
    hasAlpha: true,
    isPlanar: false,
    colorSpaceName: .deviceRGB,
    bytesPerRow: 0,
    bitsPerPixel: 0
) else {
    FileHandle.standardError.write("无法创建位图上下文\n".data(using: .utf8)!)
    exit(1)
}
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
guard let context = NSGraphicsContext.current?.cgContext else {
    FileHandle.standardError.write("无法获取 CGContext\n".data(using: .utf8)!)
    exit(1)
}

// 背景：深灰蓝渐变，呼应应用 #0c0c0f 的深色主题。
let bgColors = [
    NSColor(calibratedRed: 0.086, green: 0.090, blue: 0.125, alpha: 1.0).cgColor,
    NSColor(calibratedRed: 0.035, green: 0.038, blue: 0.062, alpha: 1.0).cgColor,
]
if let gradient = CGGradient(
    colorsSpace: CGColorSpaceCreateDeviceRGB(),
    colors: bgColors as CFArray,
    locations: [0.0, 1.0]
) {
    context.drawLinearGradient(
        gradient,
        start: CGPoint(x: 0, y: CGFloat(height)),
        end: CGPoint(x: CGFloat(width), y: 0),
        options: []
    )
}

// 细边框，让背景在白色 Finder 窗口里也有清晰边界。
context.setStrokeColor(NSColor(calibratedWhite: 1.0, alpha: 0.08).cgColor)
context.setLineWidth(1)
context.stroke(CGRect(x: 0.5, y: 0.5, width: CGFloat(width) - 1, height: CGFloat(height) - 1))

// 中间箭头：蓝 → 紫 → 粉渐变，指向右侧 Applications。
// 视觉坐标 y=210；CoreGraphics 原点在左下，这里 y 轴翻转后直接用 210。
// 图标按 Finder position（左上角坐标）放在 {100,200} 与 {460,200}，图标 128px，
// 因此两图标中心分别约在 (164,264) 与 (524,264)，箭头对准 y=264 的空隙。
let lineStart = CGFloat(250)
let lineEnd = CGFloat(430)
let arrowY = CGFloat(264)
let arrowColors = [
    NSColor(calibratedRed: 0.24, green: 0.55, blue: 0.98, alpha: 1.0).cgColor,
    NSColor(calibratedRed: 0.56, green: 0.36, blue: 0.96, alpha: 1.0).cgColor,
    NSColor(calibratedRed: 0.96, green: 0.30, blue: 0.66, alpha: 1.0).cgColor,
]
context.saveGState()
// 先构造线身 + 箭头三角形路径，裁剪后再画渐变，避免渐变铺满整张背景。
context.move(to: CGPoint(x: lineStart, y: arrowY - 2))
context.addLine(to: CGPoint(x: lineEnd - 12, y: arrowY - 2))
context.addLine(to: CGPoint(x: lineEnd - 12, y: arrowY - 10))
context.addLine(to: CGPoint(x: lineEnd, y: arrowY))
context.addLine(to: CGPoint(x: lineEnd - 12, y: arrowY + 10))
context.addLine(to: CGPoint(x: lineEnd - 12, y: arrowY + 2))
context.addLine(to: CGPoint(x: lineStart, y: arrowY + 2))
context.closePath()
context.clip()
if let arrowGradient = CGGradient(
    colorsSpace: CGColorSpaceCreateDeviceRGB(),
    colors: arrowColors as CFArray,
    locations: [0.0, 0.55, 1.0]
) {
    context.drawLinearGradient(
        arrowGradient,
        start: CGPoint(x: lineStart, y: arrowY),
        end: CGPoint(x: lineEnd, y: arrowY),
        options: []
    )
}
context.restoreGState()

// 文字工具：按视觉坐标（从顶部算）绘制，自动居中。
func drawCentered(_ text: String, visualY: CGFloat, font: NSFont, color: NSColor) {
    let paragraph = NSMutableParagraphStyle()
    paragraph.alignment = .center
    let attributes: [NSAttributedString.Key: Any] = [
        .font: font,
        .foregroundColor: color,
        .paragraphStyle: paragraph,
    ]
    let textWidth = (text as NSString).size(withAttributes: attributes).width
    let cgY = CGFloat(height) - visualY - font.pointSize
    (text as NSString).draw(
        at: NSPoint(x: (CGFloat(width) - textWidth) / 2, y: cgY),
        withAttributes: attributes
    )
}

// 主提示 + 副提示。
drawCentered(
    "将 ForU 拖到 Applications 完成安装",
    visualY: 36,
    font: NSFont.systemFont(ofSize: 20, weight: .semibold),
    color: NSColor(calibratedWhite: 0.94, alpha: 1.0)
)
drawCentered(
    "Drag ForU to Applications to install",
    visualY: 70,
    font: NSFont.systemFont(ofSize: 14, weight: .regular),
    color: NSColor(calibratedWhite: 0.55, alpha: 1.0)
)

// 底部品牌小字。
drawCentered(
    "ForU · 纯本地大模型桌面客户端",
    visualY: 384,
    font: NSFont.systemFont(ofSize: 12, weight: .regular),
    color: NSColor(calibratedWhite: 0.38, alpha: 1.0)
)

NSGraphicsContext.restoreGraphicsState()

guard let png = bitmap.representation(using: .png, properties: [:]) else {
    FileHandle.standardError.write("PNG 编码失败\n".data(using: .utf8)!)
    exit(1)
}
do {
    try png.write(to: URL(fileURLWithPath: outputPath))
    print("已生成 \(outputPath)（\(width)x\(height)）")
} catch {
    FileHandle.standardError.write("写入失败: \(error)\n".data(using: .utf8)!)
    exit(1)
}
