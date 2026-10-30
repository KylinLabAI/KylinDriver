package io.kylinlab.kylindriver

/**
 * A small JSON reader for the one payload the core returns as JSON: the listing
 * (`kd_list` writes `{"items":[{path,size,state,marker,local}],"next":""}`).
 *
 * The JVM wrapper is deliberately dependency-free — no third-party JSON library,
 * no build tool that would fetch one — so this parses the subset of JSON the
 * core emits: objects, arrays, strings (with escapes), numbers, booleans and
 * null. Values map to `Map<String, Any?>`, `List<Any?>`, `String`, `Long`,
 * `Double`, `Boolean` and `null`.
 */
internal object Json {
    fun parse(text: String): Any? {
        val parser = Parser(text)
        val value = parser.value()
        parser.skipWhitespace()
        if (!parser.atEnd()) {
            throw IllegalArgumentException("trailing content at offset ${parser.offset()}")
        }
        return value
    }

    private class Parser(private val source: String) {
        private var index = 0

        fun atEnd(): Boolean = index >= source.length

        fun offset(): Int = index

        fun skipWhitespace() {
            while (index < source.length && source[index].isWhitespace()) {
                index++
            }
        }

        fun value(): Any? {
            skipWhitespace()
            val next = peek() ?: fail("unexpected end of input")
            return when (next) {
                '{' -> readObject()
                '[' -> readArray()
                '"' -> readString()
                't' -> readKeyword("true", true)
                'f' -> readKeyword("false", false)
                'n' -> readKeyword("null", null)
                else -> if (next == '-' || next.isDigit()) readNumber() else fail("unexpected '$next'")
            }
        }

        private fun readObject(): Map<String, Any?> {
            expect('{')
            val result = LinkedHashMap<String, Any?>()
            skipWhitespace()
            if (peek() == '}') {
                index++
                return result
            }
            while (true) {
                skipWhitespace()
                val key = readString()
                skipWhitespace()
                expect(':')
                result[key] = value()
                skipWhitespace()
                when (peek()) {
                    ',' -> index++
                    '}' -> {
                        index++
                        return result
                    }
                    else -> fail("expected ',' or '}'")
                }
            }
        }

        private fun readArray(): List<Any?> {
            expect('[')
            val result = ArrayList<Any?>()
            skipWhitespace()
            if (peek() == ']') {
                index++
                return result
            }
            while (true) {
                result += value()
                skipWhitespace()
                when (peek()) {
                    ',' -> index++
                    ']' -> {
                        index++
                        return result
                    }
                    else -> fail("expected ',' or ']'")
                }
            }
        }

        private fun readString(): String {
            expect('"')
            val out = StringBuilder()
            while (true) {
                if (atEnd()) fail("unterminated string")
                val c = source[index++]
                when (c) {
                    '"' -> return out.toString()
                    '\\' -> {
                        if (atEnd()) fail("unterminated escape")
                        when (val escaped = source[index++]) {
                            '"' -> out.append('"')
                            '\\' -> out.append('\\')
                            '/' -> out.append('/')
                            'b' -> out.append('\b')
                            'f' -> out.append('\u000C')
                            'n' -> out.append('\n')
                            'r' -> out.append('\r')
                            't' -> out.append('\t')
                            'u' -> {
                                if (index + 4 > source.length) fail("truncated \\u escape")
                                val code = source.substring(index, index + 4).toIntOrNull(16)
                                    ?: fail("bad \\u escape")
                                out.append(code.toChar())
                                index += 4
                            }
                            else -> fail("bad escape '\\$escaped'")
                        }
                    }
                    else -> out.append(c)
                }
            }
        }

        private fun readNumber(): Number {
            val start = index
            if (peek() == '-') index++
            while (!atEnd() && (source[index].isDigit() || source[index] in ".eE+-")) {
                index++
            }
            val text = source.substring(start, index)
            return if (text.any { it == '.' || it == 'e' || it == 'E' }) {
                text.toDoubleOrNull() ?: fail("bad number '$text'")
            } else {
                text.toLongOrNull() ?: fail("bad number '$text'")
            }
        }

        private fun readKeyword(word: String, value: Any?): Any? {
            if (!source.startsWith(word, index)) {
                fail("expected '$word'")
            }
            index += word.length
            return value
        }

        private fun peek(): Char? = if (index < source.length) source[index] else null

        private fun expect(wanted: Char) {
            if (peek() != wanted) {
                fail("expected '$wanted'")
            }
            index++
        }

        private fun fail(message: String): Nothing =
            throw IllegalArgumentException("$message at offset $index")
    }
}
