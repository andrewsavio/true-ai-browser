"""Serve the owned loopback pages used by the head-to-head benchmark."""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit


FORM = """
<label for="subject">Subject</label><input id="subject" name="subject">
"""
CATALOGUE = "".join(f'<a href="/course">Programme {index}</a>' for index in range(120))
PAGES = {
    "/catalogue": f'<main><h1>Course catalogue</h1>{CATALOGUE}'
                  '<footer><p>Contact: courses@example.test</p></footer></main>',
    "/links": '<a id="course" href="/course">View course</a>',
    "/course": '<h1>Practical Rust course</h1><p>Duration: four months</p>',
    "/editor": FORM + """
        <a id="jump" href="#help">Jump to help</a>
        <button id="save">Save draft</button><output id="result">No draft</output>
        <p id="help">Draft help</p>
        <script>
        document.getElementById("save").addEventListener("click", () => {
            document.getElementById("result").textContent =
                "Draft saved: " + document.getElementById("subject").value;
        });
        </script>""",
    "/submit": '<form method="get" action="/confirm">' + FORM
               + '<button id="submit">Send request</button></form>',
    "/details": '<details><summary id="expand">Show syllabus</summary>'
                '<p id="syllabus">Week one: Rust ownership</p></details>',
    "/fetch": """
        <button id="load">Load availability</button>
        <output id="availability">Availability pending</output>
        <script>
        document.getElementById("load").addEventListener("click", async () => {
            const reply = await fetch("/availability");
            document.getElementById("availability").textContent = await reply.text();
        });
        </script>""",
}


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        url = urlsplit(self.path)
        content = PAGES.get(url.path)
        mime = "text/html; charset=utf-8"
        if url.path == "/confirm":
            subject = parse_qs(url.query).get("subject")
            content = "<h1>Request received</h1>" if subject == ["Printer offline"] else None
        if url.path == "/availability":
            content, mime = "Availability: three places", "text/plain; charset=utf-8"
        if content is None:
            self.send_error(404)
            return
        if mime.startswith("text/html"):
            content = '<!doctype html><meta charset="utf-8">' + content
        body = content.encode()
        self.send_response(200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=8128)
    args = parser.parse_args()
    with ThreadingHTTPServer(("127.0.0.1", args.port), Fixture) as server:
        print(f"http://127.0.0.1:{server.server_port}", flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
