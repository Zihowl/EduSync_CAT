#!/usr/bin/env python3
import mimetypes
import os
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

ROOT = "/home/zihowl/Documentos/8vo/Proyecto_IDS_II/EduSync_CAT/frontend/www"
HOST = "127.0.0.1"
PORT = 8100

mimetypes.add_type("application/javascript", ".js")
mimetypes.add_type("application/javascript", ".mjs")
mimetypes.add_type("text/css", ".css")
mimetypes.add_type("application/wasm", ".wasm")
mimetypes.add_type("image/svg+xml", ".svg")

SECURITY_HEADERS = {
    "Strict-Transport-Security": "max-age=31536000; includeSubDomains",
    "X-Frame-Options": "DENY",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "strict-origin-when-cross-origin",
    "Permissions-Policy": "camera=(), microphone=(), geolocation=()",
    "Content-Security-Policy": (
        "default-src 'self'; "
        "script-src 'self' 'unsafe-inline'; "
        "style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; "
        "font-src 'self' data: https://fonts.gstatic.com; "
        "img-src 'self' data: blob: https:; "
        "connect-src 'self' wss://cat.zihowl.dev https://cat.zihowl.dev https://dog.zihowl.dev wss://dog.zihowl.dev; "
        "frame-ancestors 'none'; "
        "object-src 'none'; "
        "base-uri 'self'; "
        "form-action 'self'"
    ),
}


class SPAHandler(SimpleHTTPRequestHandler):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, directory=ROOT, **kwargs)

    def end_headers(self):
        for key, value in SECURITY_HEADERS.items():
            self.send_header(key, value)
        super().end_headers()

    def do_GET(self):
        path = self.path.split("?", 1)[0].split("#", 1)[0]
        full = os.path.normpath(os.path.join(ROOT, path.lstrip("/")))
        try:
            in_root = os.path.commonpath([full, ROOT]) == ROOT
        except ValueError:
            in_root = False
        if not in_root:
            self.send_error(403)
            return
        if not os.path.isfile(full) and not os.path.isdir(full):
            self.path = "/index.html"
        elif os.path.isdir(full) and not os.path.isfile(os.path.join(full, "index.html")):
            self.path = "/index.html"
        return super().do_GET()

    def log_message(self, format, *args):
        print("%s - - [%s] %s" % (self.address_string(), self.log_date_time_string(), format % args), flush=True)


if __name__ == "__main__":
    server = ThreadingHTTPServer((HOST, PORT), SPAHandler)
    print(f"SPA server listening on http://{HOST}:{PORT}", flush=True)
    server.serve_forever()
