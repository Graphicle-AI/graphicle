import threading
import unittest
from http.client import IncompleteRead
from http.server import BaseHTTPRequestHandler, HTTPServer

from graphicle_sdk import Client, GraphicleError, GraphiclePermissionError


class InterruptedResponseTests(unittest.TestCase):
    def request(self, status: int, *, chunked: bool = False) -> GraphicleError:
        calls = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                calls.append(self.path)
                self.rfile.read(int(self.headers["Content-Length"]))
                self.send_response(status)
                self.send_header("Retry-After", "15")
                if chunked:
                    self.send_header("Transfer-Encoding", "chunked")
                else:
                    self.send_header("Content-Length", "128")
                self.end_headers()
                # The connection closes early, even though this prefix is itself valid JSON.
                self.wfile.write(b'80\r\n' if chunked else b'')
                self.wfile.write(b'{"error":"partial"}')

        with HTTPServer(("127.0.0.1", 0), Handler) as server:
            thread = threading.Thread(target=server.serve_forever, args=(0.01,))
            thread.start()
            try:
                client = Client(f"http://127.0.0.1:{server.server_port}", "ws", "token", timeout=5)
                with self.assertRaises(GraphicleError) as raised:
                    client.command("register", project_key="notes")
            finally:
                server.shutdown()
                thread.join()
        self.assertEqual(calls, ["/api/workspaces/ws/repositories/command"])
        return raised.exception

    def test_incomplete_success_is_a_transport_failure(self):
        for chunked in (False, True):
            with self.subTest(chunked=chunked):
                error = self.request(200, chunked=chunked)
                self.assertIsNone(error.status)
                self.assertIsNone(error.body)
                self.assertIsInstance(error.__cause__, IncompleteRead)
                self.assertNotIn("partial", str(error))

    def test_incomplete_error_preserves_the_http_status_and_retry_delay(self):
        for code in (403, 429, 503):
            with self.subTest(status=code):
                error = self.request(code)
                self.assertEqual(error.status, code)
                self.assertEqual(error.retry_after, 15)
                self.assertIsNone(error.body)
                self.assertEqual(error.message, f"HTTP {code}")
                self.assertEqual(isinstance(error, GraphiclePermissionError), code == 403)
