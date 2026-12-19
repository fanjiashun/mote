import AppKit
import Foundation
import PDFKit
import UniformTypeIdentifiers

/// 异步文件面板完成回调：第一个参数为调用方透传上下文指针，第二个参数为 UTF-8 路径（取消时为 nil）。
public typealias MoteDialogCompletion = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?) -> Void

/// 异步弹出 macOS 原生保存文件对话框（限定 .docx），基于 `panel.begin` 彻底不阻塞主线程 RunLoop；
/// 对话框关闭后通过 `callback(ctx, path)` 回传结果（取消时 `path` 为 `nil`）。
@_cdecl("mote_show_save_docx_panel")
public func mote_show_save_docx_panel(
    _ defaultFilenamePtr: UnsafePointer<CChar>?,
    _ panelTitlePtr: UnsafePointer<CChar>?,
    _ promptPtr: UnsafePointer<CChar>?,
    _ callback: MoteDialogCompletion?,
    _ ctx: UnsafeMutableRawPointer?
) {
    // 同步拷贝 C 字符串，避免异步派发到主线程时 Rust 侧 CString 已释放导致悬垂指针
    let defaultName = defaultFilenamePtr.map { String(cString: $0) } ?? "Mote.docx"
    let panelTitle = panelTitlePtr.map { String(cString: $0) } ?? "导出为 Word 文档"
    let promptLabel = promptPtr.map { String(cString: $0) } ?? "导出"

    DispatchQueue.main.async {
        NSApp.activate(ignoringOtherApps: true)
        let panel = NSSavePanel()
        panel.title = panelTitle
        panel.prompt = promptLabel
        panel.nameFieldStringValue = defaultName
        panel.canCreateDirectories = true
        panel.isExtensionHidden = false
        panel.allowsOtherFileTypes = false

        if let docxType = UTType(filenameExtension: "docx") {
            panel.allowedContentTypes = [docxType]
        }

        if let downloadsUrl = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask).first {
            panel.directoryURL = downloadsUrl
        }

        panel.begin { response in
            guard let cb = callback else {
                return
            }
            if response == .OK, let path = panel.url?.path, !path.isEmpty {
                path.withCString { cStr in
                    cb(ctx, cStr)
                }
            } else {
                cb(ctx, nil)
            }
        }
    }
}

/// 异步弹出 macOS 原生选择音频文件对话框，基于 `panel.begin` 彻底不阻塞主线程 RunLoop；
/// 对话框关闭后通过 `callback(ctx, path)` 回传结果（取消时 `path` 为 `nil`）。
@_cdecl("mote_show_open_audio_panel")
public func mote_show_open_audio_panel(
    _ panelTitlePtr: UnsafePointer<CChar>?,
    _ promptPtr: UnsafePointer<CChar>?,
    _ callback: MoteDialogCompletion?,
    _ ctx: UnsafeMutableRawPointer?
) {
    // 同步拷贝 C 字符串，避免异步派发到主线程时 Rust 侧 CString 已释放导致悬垂指针
    let panelTitle = panelTitlePtr.map { String(cString: $0) } ?? "选择录音文件"
    let promptLabel = promptPtr.map { String(cString: $0) } ?? "导入"

    DispatchQueue.main.async {
        NSApp.activate(ignoringOtherApps: true)
        let panel = NSOpenPanel()
        panel.title = panelTitle
        panel.prompt = promptLabel
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.resolvesAliases = true

        var types: [UTType] = [.audio]
        let extraExts = ["m4a", "mp3", "wav", "aac", "flac", "aiff", "aif", "caf", "ogg", "opus", "webm", "amr", "wma", "mp4", "mov"]
        for ext in extraExts {
            if let ut = UTType(filenameExtension: ext), !types.contains(ut) {
                types.append(ut)
            }
        }
        panel.allowedContentTypes = types

        panel.begin { response in
            guard let cb = callback else {
                return
            }
            if response == .OK, let path = panel.url?.path, !path.isEmpty {
                path.withCString { cStr in
                    cb(ctx, cStr)
                }
            } else {
                cb(ctx, nil)
            }
        }
    }
}

/// 串行化 Apple PDFKit 文档加载与文本提取，避免多线程并发调用 PDFDocument 触发内部线程安全崩溃。
private let pdfExtractLock = NSLock()

/// 使用 macOS 原生 PDFKit 从文字型 PDF 文件中提取全部页面文本（纯扫描图片型 PDF 将返回空字符串）。
/// 返回由 `strdup` 分配的 UTF-8 字符串，调用方须使用 `mote_free_c_string` 释放。
@_cdecl("mote_extract_pdf_text_from_path")
public func mote_extract_pdf_text_from_path(
    _ filePathPtr: UnsafePointer<CChar>?
) -> UnsafeMutablePointer<CChar>? {
    guard let ptr = filePathPtr else {
        return nil
    }
    let path = String(cString: ptr)
    guard !path.isEmpty else {
        return nil
    }

    pdfExtractLock.lock()
    defer { pdfExtractLock.unlock() }

    let url = URL(fileURLWithPath: path)
    guard let doc = PDFDocument(url: url) else {
        return nil
    }
    var pages: [String] = []
    let count = min(doc.pageCount, 80)
    for idx in 0..<count {
        if let page = doc.page(at: idx), let text = page.string {
            let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
            if !trimmed.isEmpty {
                pages.append(trimmed)
            }
        }
    }
    let joined = pages.joined(separator: "\n\n")
    return strdup(joined)
}

@_cdecl("mote_free_c_string")
public func mote_free_c_string(_ ptr: UnsafeMutablePointer<CChar>?) {
    if let p = ptr {
        free(p)
    }
}
