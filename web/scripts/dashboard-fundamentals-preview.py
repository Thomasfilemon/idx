"""Serve a private loopback Stock Explorer preview with a server-side staging token."""
import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

SCRIPTS = Path(__file__).resolve().parent
PUBLIC = SCRIPTS.parent / "public"
STAGING = "https://thomas-idx-screener-staging.onrender.com"
LIVE = "/api/fundamentals/live"
API_PATHS = {LIVE, "/api/fundamentals", "/api/history", "/api/quote", "/api/market"}
PILOT = {"BBCA", "BBRI", "BMRI", "TLKM", "ASII"}
MAX_BODY = 4 * 1024 * 1024


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None  # Never forward a credential to another URL.


class PreviewHandler(SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass  # Do not log request data or upstream errors.

    def list_directory(self, _):
        self.send_error(404)

    def do_GET(self):
        host = f"127.0.0.1:{self.server.server_port}"
        if (self.headers.get("Host") != host
                or self.headers.get("Origin") not in (None, f"http://{host}")
                or self.headers.get("Sec-Fetch-Site") not in (None, "same-origin", "none")):
            self.send_error(403)
            return
        url = urlsplit(self.path)
        if url.scheme or url.netloc or len(url.query) > 2048:
            self.send_error(400)
            return
        if url.path not in API_PATHS:
            if url.path.startswith("/api/"):
                self.send_error(404)
            else:
                super().do_GET()
            return

        headers = {"Accept": "application/json"}
        if url.path == LIVE:
            params = parse_qs(url.query, keep_blank_values=True)
            if set(params) != {"symbol"} or len(params["symbol"]) != 1 or params["symbol"][0] not in PILOT:
                self.send_error(400)
                return
            headers["Authorization"] = "Bearer " + self.server.token
        try:
            with build_opener(NoRedirect()).open(Request(STAGING + self.path, headers=headers),
                                                  timeout=80) as response:
                body = response.read(MAX_BODY + 1)
                if len(body) > MAX_BODY or response.headers.get_content_type() != "application/json":
                    self.send_error(502)
                    return
                self.send_response(response.status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Cache-Control", "private, no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        except HTTPError as exc:
            self.send_error(exc.code if 400 <= exc.code < 600 else 502)
        except (URLError, TimeoutError):
            self.send_error(502)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_HEAD(self):
        self.send_error(405)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8765)
    args = parser.parse_args()
    token = os.environ.get("IDX_API_FUNDAMENTALS_LIVE_TOKEN", "")
    if not re.fullmatch(r"[0-9a-fA-F]{64}", token):
        parser.error("Set the authorized staging token in IDX_API_FUNDAMENTALS_LIVE_TOKEN.")
    with tempfile.TemporaryDirectory(prefix="idx-private-preview-") as directory:
        site = Path(directory)
        subprocess.run([sys.executable, SCRIPTS / "dashboard-pages.py", site,
                        "--live-fundamentals-preview"], check=True)
        for asset in ("dashboard.css", "dashboard.js"):
            shutil.copyfile(PUBLIC / asset, site / asset)
        shutil.copytree(PUBLIC / "dashboard", site / "dashboard")
        with (site / "issuer-catalog.json").open("wb") as catalog:
            subprocess.run([sys.executable, SCRIPTS / "issuer-catalog.py"], stdout=catalog, check=True)
        with ThreadingHTTPServer(("127.0.0.1", args.port),
                                 partial(PreviewHandler, directory=directory)) as server:
            server.token = token
            print(f"Private preview: http://127.0.0.1:{server.server_port}/stock.html", flush=True)
            try:
                server.serve_forever()
            except KeyboardInterrupt:
                pass


if __name__ == "__main__":
    main()
