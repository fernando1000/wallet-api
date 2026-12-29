# A test webhook receiver for the demo: it answers 200 and prints what it got.
# Stop it with `docker compose stop hooks` to watch the API retry, start it again to see the delivery.
import http.server


class Receiver(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length", 0)))
        print("received", self.headers.get("webhook-id"), body[:160].decode(errors="replace"), flush=True)
        self.send_response(200)
        self.end_headers()

    def log_message(self, *args):
        pass


http.server.HTTPServer(("0.0.0.0", 9000), Receiver).serve_forever()
