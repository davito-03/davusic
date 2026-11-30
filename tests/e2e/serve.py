#!/usr/bin/env python3
"""Servidor estático para las pruebas de la interfaz.

Como el protocolo de archivos de Tauri, admite peticiones `Range`: sin ellas el
navegador no puede saltar a otro punto de un <audio> que aún no ha descargado
entero (`python3 -m http.server` no las admite).

Uso: serve.py <puerto> <carpeta>
"""
import os
import re
import sys
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

RANGE = re.compile(r"bytes=(\d*)-(\d*)$")


class RangeHandler(SimpleHTTPRequestHandler):
    range_remaining = None

    def end_headers(self):
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

    def send_head(self):
        header = self.headers.get("Range")
        path = self.translate_path(self.path)
        if not header or os.path.isdir(path):
            return super().send_head()
        match = RANGE.match(header.strip())
        if not match:
            return super().send_head()
        try:
            source = open(path, "rb")
        except OSError:
            self.send_error(404, "Not found")
            return None
        size = os.fstat(source.fileno()).st_size
        first, last = match.groups()
        if first == "":
            start, end = max(0, size - int(last or 0)), size - 1
        else:
            start = int(first)
            end = min(int(last), size - 1) if last else size - 1
        if start >= size or start > end:
            source.close()
            self.send_response(416)
            self.send_header("Content-Range", f"bytes */{size}")
            self.end_headers()
            return None
        self.send_response(206)
        self.send_header("Content-Type", self.guess_type(path))
        self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.send_header("Content-Length", str(end - start + 1))
        self.end_headers()
        source.seek(start)
        self.range_remaining = end - start + 1
        return source

    def copyfile(self, source, outputfile):
        remaining = self.range_remaining
        if remaining is None:
            super().copyfile(source, outputfile)
            return
        self.range_remaining = None
        while remaining > 0:
            chunk = source.read(min(65536, remaining))
            if not chunk:
                break
            outputfile.write(chunk)
            remaining -= len(chunk)

    def log_message(self, *_args):
        pass


def main():
    port, folder = int(sys.argv[1]), sys.argv[2]
    handler = partial(RangeHandler, directory=folder)
    with ThreadingHTTPServer(("127.0.0.1", port), handler) as server:
        server.serve_forever()


if __name__ == "__main__":
    main()
