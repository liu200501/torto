import SwiftUI
import UIKit

/// 微信读书：扫码或 Cookie 登录、同步书架/搜索、下载导入并回传阅读进度。
struct WereadView: View {
    @ObservedObject var library: LibraryModel
    @Environment(\.dismiss) private var dismiss
    @State private var status = ""
    @State private var busy = false
    @State private var signedIn = false
    @State private var account = ""
    @State private var cookie = ""
    @State private var qr: WereadQr?
    @State private var items: [WereadShelfItem] = []
    @State private var query = ""
    @State private var downloading: String?

    var body: some View {
        NavigationStack {
            List {
                if busy { ProgressView() }
                if !status.isEmpty { Text(status).font(.footnote).foregroundStyle(.secondary) }
                if !signedIn {
                    Section("扫码登录") {
                        Button(busy ? "请稍候…" : "获取登录二维码") {
                            Task { await startQr() }
                        }.disabled(busy)
                        if let qr {
                            if let image = UIImage(data: qr.png) {
                                Image(uiImage: image).resizable().interpolation(.none)
                                    .scaledToFit().frame(maxWidth: 220).frame(maxWidth: .infinity)
                            }
                            Text("请用微信扫码并在手机上确认登录").font(.footnote)
                        }
                    }
                    Section("Cookie 登录") {
                        TextField("粘贴网页版 Cookie，例如 wr_skey=...", text: $cookie, axis: .vertical)
                            .lineLimit(2...4)
                        Button("使用 Cookie 登录") {
                            Task { await importCookie() }
                        }.disabled(busy || cookie.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    }
                } else {
                    Section("账号") {
                        Text(account.isEmpty ? "已登录" : "当前账号：\(account)")
                        Button("刷新书架") { Task { await loadShelf() } }.disabled(busy)
                        Button("退出登录", role: .destructive) { Task { await logout() } }.disabled(busy)
                    }
                    Section("搜索") {
                        HStack {
                            TextField("书名或作者", text: $query)
                            Button("搜索") { Task { await search() } }
                                .disabled(busy || query.trimmingCharacters(in: .whitespaces).isEmpty)
                        }
                    }
                    Section("微信书架 / 搜索结果") {
                        ForEach(items, id: \.bookId) { book in
                            HStack {
                                VStack(alignment: .leading) {
                                    Text(book.title).font(.headline)
                                    Text("\(book.author.isEmpty ? "未知作者" : book.author) · \(book.readProgress)%")
                                        .font(.caption).foregroundStyle(.secondary)
                                }
                                Spacer()
                                Button(downloading == book.bookId ? "下载中…" : "下载导入") {
                                    Task { await download(book) }
                                }.disabled(downloading != nil)
                            }
                        }
                    }
                }
            }
            .navigationTitle("微信读书")
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("关闭") { dismiss() } } }
            .task { await refreshStatus() }
        }
    }

    @MainActor private func refreshStatus() async {
        guard let core = library.core else { status = "核心尚未就绪"; return }
        busy = true; defer { busy = false }
        do {
            let auth = try await core.wereadStatus()
            signedIn = auth.signedIn
            account = auth.account.isEmpty ? auth.vid : auth.account
            if signedIn { await loadShelf() } else { status = "尚未登录，可扫码或粘贴 Cookie" }
        } catch { status = "读取登录状态失败：\(error.localizedDescription)" }
    }

    @MainActor private func startQr() async {
        guard let core = library.core else { return }
        busy = true; defer { busy = false }
        do {
            let code = try await core.wereadStartQr()
            qr = code
            status = "请用微信扫码并在手机上确认"
            Task { await pollQr(code.uid) }
        } catch { status = "获取二维码失败：\(error.localizedDescription)" }
    }

    @MainActor private func pollQr(_ uid: String) async {
        guard let core = library.core else { return }
        for _ in 0..<80 {
            try? await Task.sleep(for: .seconds(1.5))
            if qr?.uid != uid { return }
            do {
                let poll = try await core.wereadPollQr(uid: uid)
                if poll.status == "confirmed" { qr = nil; status = "登录成功"; await refreshStatus(); return }
                if poll.status == "waiting" { if !poll.message.isEmpty { status = poll.message }; continue }
                qr = nil; status = poll.message.isEmpty ? "二维码已过期，请重新获取" : poll.message; return
            } catch { status = "查询扫码状态失败：\(error.localizedDescription)" }
        }
    }

    @MainActor private func importCookie() async {
        guard let core = library.core else { return }
        busy = true; defer { busy = false }
        do {
            let raw = cookie.trimmingCharacters(in: .whitespacesAndNewlines)
            let auth = try await core.wereadImportCookie(raw: raw)
            signedIn = auth.signedIn; cookie = ""
            if signedIn { await refreshStatus() } else { status = "Cookie 无效或已过期" }
        } catch { status = "Cookie 登录失败：\(error.localizedDescription)" }
    }

    @MainActor private func loadShelf() async {
        guard let core = library.core else { return }
        busy = true; defer { busy = false }
        do {
            items = try await core.wereadShelf()
            status = "书架共 \(items.count) 本"
        } catch { status = "同步书架失败：\(error.localizedDescription)" }
    }

    @MainActor private func search() async {
        guard let core = library.core else { return }
        busy = true; defer { busy = false }
        do {
            items = try await core.wereadSearch(query: query.trimmingCharacters(in: .whitespaces))
            status = "搜索结果 \(items.count) 条"
        } catch { status = "搜索失败：\(error.localizedDescription)" }
    }

    @MainActor private func logout() async {
        guard let core = library.core else { return }
        busy = true; defer { busy = false }
        do {
            try await core.wereadLogout()
            signedIn = false; items = []; qr = nil; status = "已退出登录"
        } catch { status = "退出失败：\(error.localizedDescription)" }
    }

    @MainActor private func download(_ book: WereadShelfItem) async {
        guard let core = library.core else { return }
        downloading = book.bookId
        status = "正在下载《\(book.title)》…"
        do {
            let report = try await core.wereadDownloadBook(bookId: book.bookId)
            status = report.alreadyExists ? "《\(report.title)》已在书架" : "已导入《\(report.title)》（\(report.chaptersImported) 章）"
            if !report.alreadyExists { await library.refresh() }
        } catch { status = "下载失败：\(error.localizedDescription)" }
        downloading = nil
    }
}

