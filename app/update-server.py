"""測試用的更新伺服器（HTTPS）：可以故意截斷、斷線、轉址，並記下收到的每一個要求。只在 CI 執行。

用法：python update-server.py <資料夾> <憑證.pem> <連接埠>。資料夾裡的 mode.txt 決定下載檔案時怎麼做。
"""
import http.server
import json
import pathlib
import ssl
import sys

root, cert, port = pathlib.Path(sys.argv[1]).resolve(), sys.argv[2], int(sys.argv[3])


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        with open(root / "requests.jsonl", "a", encoding="utf-8") as f:
            f.write(json.dumps({"path": self.path, "headers": list(self.headers.items())}) + "\n")
        file = (root / self.path.lstrip("/")).resolve()
        if root not in file.parents or not file.is_file():
            return self.send_error(404)
        data = file.read_bytes()
        mode = (root / "mode.txt").read_text().strip() if file.suffix == ".exe" else ""
        if mode == "redirect":
            self.send_response(302)
            self.send_header("Location", f"https://127.0.0.1:{port}{self.path}")
            self.send_header("Content-Length", "0")
            return self.end_headers()
        if mode == "short":  # 檔案本身少一半，長度也照實說
            data = data[: len(data) // 2]
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data[: len(data) // 2] if mode == "cut" else data)
        self.close_connection = True

    def log_message(self, *args):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain(cert)
server.socket = tls.wrap_socket(server.socket, server_side=True)
server.serve_forever()
