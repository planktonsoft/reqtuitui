"""A small HTTP server for the ijhttp comparison: answers the fixture's requests the same
way every time and appends each request it receives to a JSON-lines log, so two runners'
logs can be compared line by line.

Usage: python3 server.py PORT LOG
"""

import http.server
import json
import sys

# Headers both runners are asked to send by the fixture. Others (User-Agent,
# Accept-Encoding, Connection) differ between clients and say nothing about the .http file.
LOGGED_HEADERS = ("authorization", "content-type", "cookie", "x-trace")


class Handler(http.server.BaseHTTPRequestHandler):
    def handle_one(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length).decode()
        headers = {k.lower(): v for k, v in self.headers.items() if k.lower() in LOGGED_HEADERS}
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
