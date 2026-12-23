"""A small HTTP server for the ijhttp comparison: answers the fixture's requests the same
way every time and appends each request it receives to a JSON-lines log, so two runners'
logs can be compared line by line. A multipart body is logged as its parts, since each
runner picks its own boundary.

Usage: python3 server.py PORT LOG
"""

import http.server
import json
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
        entry = {"method": self.command, "path": self.path, "headers": headers, "body": body}
        with open(self.server.log, "a", encoding="utf-8") as log:
            log.write(json.dumps(entry, sort_keys=True) + "\n")
        self.reply()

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
        elif self.path.startswith("/me"):
            self.send(200, {"auth": self.headers.get("Authorization"), "path": self.path})
        else:
            self.send(404, {"error": "not found"})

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
