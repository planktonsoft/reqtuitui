"""A small HTTP server for the ijhttp comparison: answers the fixture's requests the same
way every time and appends each request it receives to a JSON-lines log, so two runners'
logs can be compared line by line. A multipart body is logged as its parts, since each
runner picks its own boundary.

Usage: python3 server.py PORT LOG
"""

import base64
import hashlib
import http.server
import json
import time
import struct
import sys

# Headers both runners are asked to send by the fixture. Others (User-Agent,
# Accept-Encoding, Connection) differ between clients and say nothing about the .http file.
LOGGED_HEADERS = ("authorization", "content-type", "cookie", "x-trace")


def read_body(rfile, headers):
    """The request body: `Content-Length` bytes, or the chunks of a chunked body, which
    ijhttp sends for multipart."""
    if "chunked" not in (headers.get("Transfer-Encoding") or "").lower():
        return rfile.read(int(headers.get("Content-Length") or 0))
    body = b""
    while True:
        size = int(rfile.readline().split(b";")[0].strip(), 16)
        if size == 0:
            while rfile.readline() not in (b"\r\n", b"\n", b""):
                pass  # trailer lines
            return body
        body += rfile.read(size)
        rfile.readline()  # the CRLF after each chunk


# The GUID RFC 6455 joins to a client's key to make the handshake's answer.
WEBSOCKET_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
TEXT, CLOSE, PING, PONG = 0x1, 0x8, 0x9, 0xA


def read_frame(rfile):
    """The next WebSocket frame from a client, as (opcode, payload), or None at the end.
    The fixture's messages are small, so fragmented messages are not put together."""
    head = rfile.read(2)
    if len(head) < 2:
        return None
    length = head[1] & 0x7F
    if length == 126:
        length = struct.unpack("!H", rfile.read(2))[0]
    elif length == 127:
        length = struct.unpack("!Q", rfile.read(8))[0]
    mask = rfile.read(4) if head[1] & 0x80 else b"\0\0\0\0"
    data = rfile.read(length)
    return head[0] & 0x0F, bytes(b ^ mask[i % 4] for i, b in enumerate(data))


def write_frame(wfile, opcode, payload):
    """Sends one unfragmented, unmasked frame, as a server does."""
    n = len(payload)
    size = bytes([n]) if n < 126 else bytes([126]) + struct.pack("!H", n)
    wfile.write(bytes([0x80 | opcode]) + size + payload)
    wfile.flush()


def parameter(header, name):
    """The parameter `name` of a header value such as `form-data; name="a"`, unquoted."""
    for pair in header.split(";")[1:]:
        key, _, value = pair.partition("=")
        if key.strip().lower() == name:
            return value.strip().strip('"')
    return None


def parts(body, content_type):
    """A multipart body as its parts: name, file name, the media type of a file part, and
    the content. Each client picks its own boundary (ijhttp makes a new one), so the
    boundary itself is left out."""
    delimiter = b"--" + parameter(content_type, "boundary").encode()
    logged = []
    for raw in body.split(delimiter)[1:]:
        if raw.startswith(b"--"):
            break
        head, _, content = raw.removeprefix(b"\r\n").partition(b"\r\n\r\n")
        fields = dict(
            (k.strip().lower(), v.strip())
            for k, _, v in (line.partition(":") for line in head.decode().split("\r\n"))
        )
        disposition = fields.get("content-disposition", "")
        filename = parameter(disposition, "filename")
        logged.append({
            "name": parameter(disposition, "name"),
            "filename": filename,
            # Text parts may get a default type from one client and none from the other.
            "type": fields.get("content-type", "").split(";")[0] if filename else None,
            "content": content.removesuffix(b"\r\n").decode(errors="replace"),
        })
    return logged


class Handler(http.server.BaseHTTPRequestHandler):
    def handle_one(self):
        if (self.headers.get("Upgrade") or "").lower() == "websocket":
            return self.websocket()
        raw = read_body(self.rfile, self.headers)
        headers = {k.lower(): v for k, v in self.headers.items() if k.lower() in LOGGED_HEADERS}
        content_type = headers.get("content-type", "")
        if content_type.lower().startswith("multipart/"):
            body = parts(raw, content_type)
            headers["content-type"] = content_type.split(";")[0]
        elif self.path == "/graphql":
            # Each client writes the query's JSON its own way (spaces, key order); what
            # it means is what must match.
            body = json.loads(raw)
        else:
            body = raw.decode()
        self.log_entry(headers, body)
        self.reply()

    def log_entry(self, headers, body):
        entry = {"method": self.command, "path": self.path, "headers": headers, "body": body}
        with open(self.server.log, "a", encoding="utf-8") as log:
            log.write(json.dumps(entry, sort_keys=True) + "\n")

    def websocket(self):
        """Echoes each text message back, and closes after one that says "bye", so both
        runners end the conversation the same way. The messages received are logged, as
        the body, once the client is gone."""
        key = (self.headers["Sec-WebSocket-Key"] + WEBSOCKET_GUID).encode()
        # The handshake is HTTP/1.1 only; the handler answers 1.0 unless told.
        self.protocol_version = "HTTP/1.1"
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", base64.b64encode(hashlib.sha1(key).digest()).decode())
        self.end_headers()
        self.wfile.flush()
        received, closing = [], False
        while (frame := read_frame(self.rfile)) is not None:
            opcode, payload = frame
            if opcode == CLOSE:
                if not closing:
                    write_frame(self.wfile, CLOSE, payload[:2])
                break
            if opcode == PING:
                write_frame(self.wfile, PONG, payload)
            elif opcode == TEXT and not closing:
                received.append(payload.decode())
                write_frame(self.wfile, TEXT, payload)
                if "bye" in received[-1]:
                    write_frame(self.wfile, CLOSE, struct.pack("!H", 1000))
                    closing = True
        headers = {k.lower(): v for k, v in self.headers.items() if k.lower() in LOGGED_HEADERS}
        self.log_entry(headers, received)
        self.close_connection = True

    do_GET = do_POST = do_PUT = do_DELETE = handle_one

    def reply(self):
        if self.path == "/health":
            self.send(200, {"ok": True})
        elif self.path == "/login":
            self.send(200, {"token": "t-42"}, [("Set-Cookie", "sid=s-7; Path=/")])
        elif self.path == "/hop":
            # Followed, the runner asks for /me?hopped=1 too; with @no-redirect it doesn't.
            self.send(302, {"to": "/me?hopped=1"}, [("Location", "/me?hopped=1")])
        elif self.path == "/graphql":
            # A GraphQL server answers 200 with an `errors` array for a query it can't
            # answer; the request still passes unless a test says otherwise.
            self.send(200, {"data": {"user": {"name": "Ada"}}, "errors": [{"message": "slow"}]})
        elif self.path.startswith("/stream/"):
            self.stream(self.path.removeprefix("/stream/"))
        elif self.path.startswith("/me"):
            self.send(200, {"auth": self.headers.get("Authorization"), "path": self.path})
        else:
            self.send(404, {"error": "not found"})

    # Bodies written in pieces, a pause between them: the three streaming types, and two
    # that are read whole however they arrive.
    STREAMS = {
        "sse": ("text/event-stream", [
            b": a comment\n\n",
            b'data: {"n": 1}\n\n',
            b"event: note\nid: 7\ndata: plain text\n\n",
            b"data: first line\ndata: second line\n\n",
            b'data: {"n": 2, "last": true}\n\n',
        ]),
        "ndjson": ("application/x-ndjson", [b'{"n": 1}\n', b'{"n": 2}\n', b'not json\n', b'{"n": 3}\n']),
        "jsonl": ("application/jsonl", [b'{"n": 1}\n', b'{"n": 2}\n']),
        "streamjson": ("application/stream+json", [b'{"n": 1}\n', b'{"n": 2}\n']),
        "json": ("application/json", [b'{"a":', b' 1}']),
    }

    def stream(self, kind):
        content_type, pieces = self.STREAMS[kind]
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Cache-Control", "no-cache")
        self.end_headers()
        try:
            for piece in pieces:
                self.wfile.write(piece)
                self.wfile.flush()
                time.sleep(0.3)
        except (BrokenPipeError, ConnectionResetError):
            pass
        self.close_connection = True

    def send(self, status, body, extra=()):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("X-Trace", "tr-9")
        for name, value in extra:
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def main():
    port, log = int(sys.argv[1]), sys.argv[2]
    server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.log = log
    server.serve_forever()


if __name__ == "__main__":
    main()
