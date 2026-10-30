// Minimal loopback WebDAV server for the wrapper's integration test.
//
// It implements only what the connector uses — Basic auth, PROPFIND Depth 0/1,
// GET, HEAD, PUT/DELETE with If-Match, MKCOL — with in-memory state, and it is
// a deliberate mirror of `wrappers/python/tests/webdav_server.py` so both
// wrappers are exercised against the same server contract. Swift has no HTTP
// server in the standard library, so this is a plain BSD-socket accept loop.

import Darwin
import Foundation

final class DavStub {
    struct Entry {
        var body: Data
        var etag: String
    }

    private let prefix = "/dav"
    private let lock = NSLock()
    private var files: [String: Entry] = [:]
    private var etagSeq = 0
    private var listenFD: Int32 = -1

    let port: UInt16

    /// Full endpoint URL including the `/dav/` prefix.
    var url: String { "http://127.0.0.1:\(port)\(prefix)/" }

    init() throws {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw DavError.socket("socket: \(errno)") }

        var reuse: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &reuse, socklen_t(MemoryLayout<Int32>.size))

        var address = sockaddr_in()
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = 0                                  // let the kernel pick
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        let bound = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.bind(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        guard bound == 0 else {
            Darwin.close(fd)
            throw DavError.socket("bind: \(errno)")
        }
        guard listen(fd, 16) == 0 else {
            Darwin.close(fd)
            throw DavError.socket("listen: \(errno)")
        }

        var actual = sockaddr_in()
        var length = socklen_t(MemoryLayout<sockaddr_in>.size)
        let named = withUnsafeMutablePointer(to: &actual) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                getsockname(fd, sa, &length)
            }
        }
        guard named == 0 else {
            Darwin.close(fd)
            throw DavError.socket("getsockname: \(errno)")
        }

        self.listenFD = fd
        self.port = UInt16(bigEndian: actual.sin_port)

        let server = Thread { [weak self] in self?.acceptLoop() }
        server.name = "kylindriver-dav-stub"
        server.start()
    }

    deinit { close() }

    /// Stop listening and unblock the accept loop.
    func close() {
        lock.lock()
        let fd = listenFD
        listenFD = -1
        lock.unlock()
        guard fd >= 0 else { return }
        shutdown(fd, SHUT_RDWR)
        Darwin.close(fd)
    }

    /// The stored bytes for a logical path ("notes/today.md"), if any.
    func bytes(of path: String) -> Data? {
        lock.lock()
        defer { lock.unlock() }
        return files[path]?.body
    }

    // MARK: - Accept loop

    private func acceptLoop() {
        while true {
            lock.lock()
            let fd = listenFD
            lock.unlock()
            guard fd >= 0 else { return }

            let conn = accept(fd, nil, nil)
            if conn < 0 { return }                            // listener closed
            var one: Int32 = 1
            setsockopt(conn, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))
            serve(conn)
            Darwin.close(conn)
        }
    }

    private func serve(_ conn: Int32) {
        guard let head = readHead(conn) else { return }
        let (request, extra) = head
        guard let method = request.method else {
            respond(conn, status: 400, body: Data(), headers: [:])
            return
        }
        if !request.path(under: prefix) { /* keep going: path check is inclusive */ }

        let logical = Self.logicalPath(request.target, prefix: prefix)
        let authorized = (request.headers["authorization"] ?? "").hasPrefix("Basic ")
        guard authorized else {
            respond(conn, status: 401, body: Data(),
                    headers: ["WWW-Authenticate": "Basic realm=\"test\""])
            return
        }

        switch method {
        case "PROPFIND":
            let depth = request.headers["depth"] ?? "1"
            respond(conn, status: 207, body: propfindXML(logical, depth: depth),
                    headers: ["Content-Type": "application/xml; charset=utf-8"])
        case "GET":
            guard let entry = lookup(logical) else { return respond(conn, status: 404) }
            respond(conn, status: 200, body: entry.body, headers: ["ETag": entry.etag])
        case "HEAD":
            guard let entry = lookup(logical) else { return respond(conn, status: 404) }
            respond(conn, status: 200, body: Data(),
                    headers: ["ETag": entry.etag, "Content-Length": "\(entry.body.count)"])
        case "PUT":
            let body = extra + readBody(conn, request: request, alreadyRead: extra.count)
            if let ifMatch = request.headers["if-match"] {
                guard let current = lookup(logical), current.etag == ifMatch else {
                    return respond(conn, status: 412)
                }
            }
            let etag = nextEtag()
            lock.lock()
            files[logical] = Entry(body: body, etag: etag)
            lock.unlock()
            respond(conn, status: 201, headers: ["ETag": etag])
        case "DELETE":
            if let ifMatch = request.headers["if-match"] {
                guard let current = lookup(logical), current.etag == ifMatch else {
                    return respond(conn, status: 412)
                }
            }
            lock.lock()
            let removed = files.removeValue(forKey: logical)
            lock.unlock()
            respond(conn, status: removed == nil ? 404 : 204)
        case "MKCOL":
            respond(conn, status: 201)
        default:
            respond(conn, status: 405)
        }
    }

    // MARK: - Plumbing

    private func lookup(_ path: String) -> Entry? {
        lock.lock()
        defer { lock.unlock() }
        return files[path]
    }

    private func nextEtag() -> String {
        lock.lock()
        defer { lock.unlock() }
        etagSeq += 1
        return "\"v\(etagSeq)\""
    }

    /// Percent-decoded, prefix-stripped, slash-trimmed logical path.
    static func logicalPath(_ target: String, prefix: String) -> String {
        let raw = target.split(separator: "?", maxSplits: 1).first.map(String.init) ?? target
        let decoded = raw.removingPercentEncoding ?? raw
        let relative = decoded.hasPrefix(prefix) ? String(decoded.dropFirst(prefix.count)) : decoded
        return relative.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
    }

    private func readHead(_ conn: Int32) -> (HTTPRequest, Data)? {
        var buffer = Data()
        var chunk = [UInt8](repeating: 0, count: 4096)
        while buffer.range(of: Data("\r\n\r\n".utf8)) == nil {
            let read = recv(conn, &chunk, chunk.count, 0)
            if read <= 0 { return nil }
            buffer.append(contentsOf: chunk[0..<read])
            if buffer.count > 1 << 20 { return nil }
        }
        guard let separator = buffer.range(of: Data("\r\n\r\n".utf8)) else { return nil }
        let headData = buffer[buffer.startIndex..<separator.lowerBound]
        let rest = Data(buffer[separator.upperBound...])
        guard let text = String(data: headData, encoding: .utf8) else { return nil }

        var lines = text.components(separatedBy: "\r\n")
        let requestLine = lines.removeFirst().split(separator: " ")
        guard requestLine.count >= 3 else { return nil }
        var headers: [String: String] = [:]
        for line in lines {
            guard let colon = line.firstIndex(of: ":") else { continue }
            let name = line[line.startIndex..<colon].lowercased()
            let value = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
            headers[name] = value
        }
        return (HTTPRequest(method: String(requestLine[0]),
                            target: String(requestLine[1]),
                            headers: headers), rest)
    }

    private func readBody(_ conn: Int32, request: HTTPRequest, alreadyRead: Int) -> Data {
        let expected = Int(request.headers["content-length"] ?? "0") ?? 0
        var body = Data()
        var remaining = expected - alreadyRead
        guard remaining > 0 else { return body }
        var chunk = [UInt8](repeating: 0, count: 16 * 1024)
        while remaining > 0 {
            let read = recv(conn, &chunk, min(chunk.count, remaining), 0)
            if read <= 0 { break }
            body.append(contentsOf: chunk[0..<read])
            remaining -= read
        }
        return body
    }

    private func respond(_ conn: Int32, status: Int, body: Data = Data(),
                         headers: [String: String] = [:]) {
        var head = "HTTP/1.1 \(status) \(Self.reason(status))\r\n"
        for (name, value) in headers { head += "\(name): \(value)\r\n" }
        if headers["Content-Length"] == nil { head += "Content-Length: \(body.count)\r\n" }
        // One request per connection: keep-alive framing belongs to real-server
        // tests, and a desynced socket here only produces false negatives.
        head += "Connection: close\r\n\r\n"
        var out = Data(head.utf8)
        out.append(body)
        out.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            var sent = 0
            while sent < raw.count {
                let written = send(conn, base.advanced(by: sent), raw.count - sent, 0)
                if written <= 0 { return }
                sent += written
            }
        }
    }

    private static func reason(_ status: Int) -> String {
        switch status {
        case 200: return "OK"
        case 201: return "Created"
        case 204: return "No Content"
        case 207: return "Multi-Status"
        case 400: return "Bad Request"
        case 401: return "Unauthorized"
        case 404: return "Not Found"
        case 405: return "Method Not Allowed"
        case 412: return "Precondition Failed"
        default: return "Status"
        }
    }

    // MARK: - PROPFIND body

    private func propfindXML(_ path: String, depth: String) -> Data {
        lock.lock()
        let snapshot = files
        lock.unlock()

        var parts = ["<?xml version=\"1.0\" encoding=\"utf-8\"?>",
                     "<D:multistatus xmlns:D=\"DAV:\">",
                     Self.responseXML(path: path, isDirectory: true, entry: nil)]
        if depth != "0" {
            let (directories, contained) = Self.children(of: snapshot.keys.sorted(), prefix: path)
            for directory in directories {
                parts.append(Self.responseXML(path: Self.join(path, directory),
                                              isDirectory: true, entry: nil))
            }
            for file in contained {
                parts.append(Self.responseXML(path: file, isDirectory: false,
                                              entry: snapshot[file]))
            }
        }
        parts.append("</D:multistatus>")
        return Data(parts.joined().utf8)
    }

    private static func join(_ prefix: String, _ name: String) -> String {
        prefix.isEmpty ? name : "\(prefix)/\(name)"
    }

    private static func children(of paths: [String], prefix: String) -> ([String], [String]) {
        var directories = Set<String>()
        var files: [String] = []
        for path in paths {
            let rest: String
            if prefix.isEmpty {
                rest = path
            } else if path.hasPrefix(prefix + "/") {
                rest = String(path.dropFirst(prefix.count + 1))
            } else {
                continue
            }
            if let slash = rest.firstIndex(of: "/") {
                directories.insert(String(rest[rest.startIndex..<slash]))
            } else {
                files.append(path)
            }
        }
        return (directories.sorted(), files)
    }

    private static func responseXML(path: String, isDirectory: Bool, entry: Entry?) -> String {
        var href = "/dav/"
        if !path.isEmpty {
            href += path.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? path
            if isDirectory { href += "/" }
        }
        var parts = ["<D:response><D:href>\(escape(href))</D:href><D:propstat><D:prop>"]
        if isDirectory {
            parts.append("<D:resourcetype><D:collection/></D:resourcetype>")
        } else {
            parts.append("<D:resourcetype/>")
            if let entry {
                parts.append("<D:getetag>\(escape(entry.etag))</D:getetag>")
                parts.append("<D:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</D:getlastmodified>")
                parts.append("<D:getcontentlength>\(entry.body.count)</D:getcontentlength>")
            }
        }
        parts.append("</D:prop></D:propstat></D:response>")
        return parts.joined()
    }

    private static func escape(_ text: String) -> String {
        text.replacingOccurrences(of: "&", with: "&amp;")
            .replacingOccurrences(of: "<", with: "&lt;")
            .replacingOccurrences(of: ">", with: "&gt;")
    }
}

private struct HTTPRequest {
    let method: String?
    let target: String
    let headers: [String: String]

    func path(under prefix: String) -> Bool { target.hasPrefix(prefix) }
}

enum DavError: Error, CustomStringConvertible {
    case socket(String)

    var description: String {
        switch self {
        case .socket(let detail): return "DavStub: \(detail)"
        }
    }
}
