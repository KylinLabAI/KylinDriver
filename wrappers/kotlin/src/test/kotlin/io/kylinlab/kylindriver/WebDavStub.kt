package io.kylinlab.kylindriver

import com.sun.net.httpserver.HttpExchange
import com.sun.net.httpserver.HttpServer
import java.net.InetSocketAddress
import java.net.URLEncoder
import java.nio.charset.StandardCharsets
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger

/**
 * Minimal loopback WebDAV server for the wrapper's integration test.
 *
 * It implements only what the connector uses — Basic auth, PROPFIND Depth 0/1,
 * GET, HEAD, PUT/DELETE with If-Match, MKCOL — with in-memory state, and it is
 * a deliberate mirror of `wrappers/python/tests/webdav_server.py` and
 * `wrappers/swift/.../DavStub.swift`, so every wrapper is exercised against the
 * same server contract. The JDK's own `HttpServer` supplies the HTTP framing.
 */
internal class WebDavStub : AutoCloseable {
    private data class Entry(val body: ByteArray, val etag: String)

    private val prefix = "/dav"
    private val files = ConcurrentHashMap<String, Entry>()
    private val etagSeq = AtomicInteger()
    private val server: HttpServer = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0)

    val port: Int
        get() = server.address.port

    /** Full endpoint URL including the `/dav/` prefix. */
    val url: String
        get() = "http://127.0.0.1:$port$prefix/"

    init {
        server.createContext("/") { exchange -> serve(exchange) }
        server.executor = Executors.newCachedThreadPool { runnable ->
            Thread(runnable, "kylindriver-dav-stub").apply { isDaemon = true }
        }
        server.start()
    }

    override fun close() {
        server.stop(0)
    }

    /** The stored bytes for a logical path ("notes/today.md"), if any. */
    fun bytesOf(path: String): ByteArray? = files[path]?.body

    private fun serve(exchange: HttpExchange) {
        try {
            val authorized = exchange.requestHeaders.getFirst("Authorization")
                ?.startsWith("Basic ") == true
            if (!authorized) {
                exchange.responseHeaders.add("WWW-Authenticate", "Basic realm=\"test\"")
                respond(exchange, 401, ByteArray(0))
                return
            }
            val logical = logicalPath(exchange.requestURI.path)
            when (exchange.requestMethod.uppercase()) {
                "PROPFIND" -> {
                    val depth = exchange.requestHeaders.getFirst("Depth") ?: "1"
                    respond(
                        exchange, 207, propfindXml(logical, depth),
                        "application/xml; charset=utf-8",
                    )
                }
                "GET" -> {
                    val entry = files[logical]
                    if (entry == null) {
                        respond(exchange, 404, ByteArray(0))
                    } else {
                        exchange.responseHeaders.add("ETag", entry.etag)
                        respond(exchange, 200, entry.body)
                    }
                }
                "HEAD" -> {
                    val entry = files[logical]
                    if (entry == null) {
                        respond(exchange, 404, ByteArray(0))
                    } else {
                        exchange.responseHeaders.add("ETag", entry.etag)
                        exchange.responseHeaders.add("Content-Length", entry.body.size.toString())
                        respond(exchange, 200, null)
                    }
                }
                "PUT" -> {
                    val body = exchange.requestBody.readBytes()
                    val ifMatch = exchange.requestHeaders.getFirst("If-Match")
                    if (ifMatch != null && files[logical]?.etag != ifMatch) {
                        respond(exchange, 412, ByteArray(0))
                        return
                    }
                    val etag = "\"v${etagSeq.incrementAndGet()}\""
                    files[logical] = Entry(body, etag)
                    exchange.responseHeaders.add("ETag", etag)
                    respond(exchange, 201, ByteArray(0))
                }
                "DELETE" -> {
                    val ifMatch = exchange.requestHeaders.getFirst("If-Match")
                    if (ifMatch != null && files[logical]?.etag != ifMatch) {
                        respond(exchange, 412, ByteArray(0))
                        return
                    }
                    respond(exchange, if (files.remove(logical) == null) 404 else 204, ByteArray(0))
                }
                "MKCOL" -> respond(exchange, 201, ByteArray(0))
                else -> respond(exchange, 405, ByteArray(0))
            }
        } finally {
            exchange.close()
        }
    }

    private fun respond(
        exchange: HttpExchange,
        status: Int,
        body: ByteArray?,
        contentType: String? = null,
    ) {
        if (contentType != null) {
            exchange.responseHeaders.add("Content-Type", contentType)
        }
        if (body == null) {
            exchange.sendResponseHeaders(status, -1)
            return
        }
        exchange.sendResponseHeaders(status, if (body.isEmpty()) -1 else body.size.toLong())
        if (body.isNotEmpty()) {
            exchange.responseBody.write(body)
        }
    }

    /** Prefix-stripped, slash-trimmed logical path. */
    private fun logicalPath(path: String): String =
        (if (path.startsWith(prefix)) path.substring(prefix.length) else path).trim('/')

    private fun propfindXml(path: String, depth: String): ByteArray {
        val snapshot = files.toMap()
        val parts = StringBuilder()
        parts.append("<?xml version=\"1.0\" encoding=\"utf-8\"?>")
        parts.append("<D:multistatus xmlns:D=\"DAV:\">")
        parts.append(responseXml(path, isDirectory = true, entry = null))
        if (depth != "0") {
            val children = children(snapshot.keys.sorted(), path)
            for (directory in children.first) {
                parts.append(responseXml(join(path, directory), isDirectory = true, entry = null))
            }
            for (file in children.second) {
                parts.append(responseXml(file, isDirectory = false, entry = snapshot[file]))
            }
        }
        parts.append("</D:multistatus>")
        return parts.toString().toByteArray(StandardCharsets.UTF_8)
    }

    private fun join(prefixPath: String, name: String): String =
        if (prefixPath.isEmpty()) name else "$prefixPath/$name"

    private fun children(paths: List<String>, prefixPath: String): Pair<List<String>, List<String>> {
        val directories = linkedSetOf<String>()
        val files = mutableListOf<String>()
        for (path in paths) {
            val rest = when {
                prefixPath.isEmpty() -> path
                path.startsWith("$prefixPath/") -> path.substring(prefixPath.length + 1)
                else -> continue
            }
            val slash = rest.indexOf('/')
            if (slash >= 0) {
                directories += rest.substring(0, slash)
            } else {
                files += path
            }
        }
        return directories.sorted() to files
    }

    private fun responseXml(path: String, isDirectory: Boolean, entry: Entry?): String {
        var href = "$prefix/"
        if (path.isNotEmpty()) {
            href += path.split('/').joinToString("/") { encode(it) }
            if (isDirectory) href += "/"
        }
        val parts = StringBuilder()
        parts.append("<D:response><D:href>").append(escape(href)).append("</D:href><D:propstat><D:prop>")
        if (isDirectory) {
            parts.append("<D:resourcetype><D:collection/></D:resourcetype>")
        } else {
            parts.append("<D:resourcetype/>")
            if (entry != null) {
                parts.append("<D:getetag>").append(escape(entry.etag)).append("</D:getetag>")
                parts.append("<D:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</D:getlastmodified>")
                parts.append("<D:getcontentlength>").append(entry.body.size).append("</D:getcontentlength>")
            }
        }
        parts.append("</D:prop></D:propstat></D:response>")
        return parts.toString()
    }

    private fun encode(segment: String): String =
        URLEncoder.encode(segment, StandardCharsets.UTF_8).replace("+", "%20")

    private fun escape(text: String): String =
        text.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
}
