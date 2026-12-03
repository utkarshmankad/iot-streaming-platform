"""Drop one successful telemetry response per test tenant and hold its retries."""

from hashlib import sha256
from http.client import HTTPConnection, HTTPException
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import threading

STATE = Path("/tmp/iot-upload-fault")
TELEMETRY = "/internal/v1/telemetry/batches"
PROTOBUF = "application/x-protobuf"
LIMIT = 1_100_000
LOCK = threading.Lock()


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != TELEMETRY:
            self.send_error(404)
            return
        authorization = self.headers.get("Authorization", "")
        if not authorization.startswith("Bearer "):
            self.send_error(401)
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            self.send_error(400)
            return
        if not 0 <= length <= LIMIT:
            self.send_error(413)
            return
        body = self.rfile.read(length)
        if not (STATE / "armed").exists():
            self.forward(body, authorization)
            return
        # Use the generated test credential only to distinguish streams in memory.
        stream = sha256(authorization.encode()).hexdigest()
        with LOCK:
            marker = STATE / f"lost-{stream}"
            if marker.exists():
                self.send_error(503)
                return
            self.forward(body, authorization, drop=marker)

    def forward(self, body, authorization, drop=None):
        headers = {"Authorization": authorization, "Content-Type": PROTOBUF, "Accept": PROTOBUF}
        conn = HTTPConnection("backend", 8080, timeout=3)
        try:
            conn.request("POST", TELEMETRY, body, headers)
            response = conn.getresponse()
            status, payload = response.status, response.read(LIMIT + 1)
            if len(payload) > LIMIT:
                self.send_error(502)
                return
            if drop is not None and status == 200:
                drop.touch()
                self.close_connection = True
                return
            self.send_response(status)
            self.send_header("Content-Type", PROTOBUF)
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
        except (OSError, HTTPException):
            self.close_connection = True
        finally:
            conn.close()

    def log_message(self, *_):
        pass


if __name__ == "__main__":
    STATE.mkdir(exist_ok=True)
    ThreadingHTTPServer(("0.0.0.0", 8080), Handler).serve_forever()
